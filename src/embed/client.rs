use crate::config::model::LocalModelConfig;
use crate::local_model::egress::QuietSend;
use crate::local_model::egress::{self, ModelTarget, ModelTimeouts};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const EMBED_LABEL: &str = "Local embedding model server";

pub const MAX_BATCH_SIZE: usize = 8;

#[derive(Debug, Clone)]
pub struct Dimensions {
    pub dimensions: usize,
    pub model_name: String,
    pub active: bool,
}

impl Dimensions {
    pub fn new(dims: usize) -> Self {
        Self {
            dimensions: dims,
            model_name: String::new(),
            active: dims > 0,
        }
    }
}

/// True when an embedding server URL is set via `local_model.base_url` or
/// `local_model.embedding_url`. Shared by the semantic embedder, readiness,
/// doctor, and index refuse path so gates cannot drift.
pub fn is_embedding_backend_configured(config: &LocalModelConfig) -> bool {
    embedding_endpoint_url(config).is_some()
}

/// Embed HTTP endpoint: `embedding_url` when set, else `base_url`.
/// Completions `base_url` (8081) is not the embed port when `embedding_url` (8083) is set.
pub fn embedding_endpoint_url(config: &LocalModelConfig) -> Option<&str> {
    config
        .embedding_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .or_else(|| {
            let base = config.base_url.trim();
            (!base.is_empty()).then_some(base)
        })
}

/// Optional embed callers skip HTTP when the embed URL is unset or TCP-closed (0285).
pub fn optional_embed_tcp_down(config: &LocalModelConfig) -> bool {
    match embedding_endpoint_url(config) {
        None => true,
        // 0614 D2: refused (offline) counts as down — the existing skip, no socket.
        Some(url) => match egress::authorize(&ModelTarget::model(url, EMBED_LABEL)) {
            Ok(target) => !target.probe(Duration::from_millis(500)),
            Err(_) => true,
        },
    }
}

/// 0614 D2: the reason optional embed callers are skipped when an embedding
/// endpoint is configured but model network access is refused (offline), so
/// callers can name it in their existing warnings. `None` otherwise.
pub fn optional_embed_offline_reason(config: &LocalModelConfig) -> Option<&'static str> {
    embedding_endpoint_url(config)?;
    egress::check_offline()
        .err()
        .map(|_| crate::local_model::cloud_policy::MODEL_NETWORK_DISABLED_MSG)
}

pub fn check_local_model(config: &LocalModelConfig) -> Result<Dimensions, String> {
    let Some(url) = embedding_endpoint_url(config) else {
        return Ok(Dimensions {
            dimensions: 0,
            model_name: String::new(),
            active: false,
        });
    };

    // 0614 D2: name the offline flag instead of claiming the server is unreachable.
    let target = egress::authorize(&ModelTarget::model(url, EMBED_LABEL))
        .map_err(|refusal| refusal.reason().to_string())?;

    // CR3: Increased from 150ms to 500ms to prevent false negatives on WSL/container hosts.
    if !target.probe(Duration::from_millis(500)) {
        return Err(format!(
            "Local embedding model server at {} is unreachable",
            egress::shown_origin(url)
        ));
    }

    let vectors = match embed_batch(url, &config.embedding_model, &["ping"], config.timeout_secs) {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!("Probe failed at {}", egress::shown_origin(url));
            return Err(e);
        }
    };

    let dims = vectors.first().map(|v| v.len()).unwrap_or(0);
    tracing::debug!(
        "Probe at {} returned {} dimensions",
        egress::shown_origin(url),
        dims
    );

    Ok(Dimensions {
        dimensions: dims,
        model_name: config.embedding_model.clone(),
        active: dims > 0,
    })
}

pub fn embed_long_text(config: &LocalModelConfig, text: &str) -> Result<Vec<f32>, String> {
    embed_long_text_over(&EmbedConnection::default(), config, text)
}

pub(crate) fn embed_long_text_over(
    connection: &EmbedConnection,
    config: &LocalModelConfig,
    text: &str,
) -> Result<Vec<f32>, String> {
    // Estimate four bytes per token, with a cap for backends with smaller input limits.
    let max_bytes = config.context_window.saturating_mul(4).min(2000);
    if max_bytes == 0 {
        return Err("Embedding context window must be positive".to_string());
    }
    let chunks = text_chunks(text, max_bytes);
    let vectors = embed_inputs(connection, config, &chunks)?;
    let width = vectors
        .first()
        .ok_or_else(|| "No embedding returned".to_string())?
        .len();

    let mut pooled = vec![0.0_f64; width];
    for vector in &vectors {
        for (sum, &value) in pooled.iter_mut().zip(vector) {
            *sum += f64::from(value);
        }
    }
    Ok(pooled
        .into_iter()
        .map(|sum| (sum / vectors.len() as f64) as f32)
        .collect())
}

fn text_chunks(text: &str, max_bytes: usize) -> Vec<&str> {
    if text.len() <= max_bytes {
        return vec![text];
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let end = text.floor_char_boundary(start.saturating_add(max_bytes));
        chunks.push(&text[start..end]);
        if end == text.len() {
            break;
        }
        let next_start = text.floor_char_boundary(end.saturating_sub(256));
        start = next_start.max(text.ceil_char_boundary(start + 1));
    }
    chunks
}

pub(crate) fn embed_inputs(
    connection: &EmbedConnection,
    config: &LocalModelConfig,
    texts: &[&str],
) -> Result<Vec<Vec<f32>>, String> {
    let url = embedding_endpoint_url(config)
        .ok_or_else(|| "Embedding backend not configured".to_string())?;
    let mut vectors = Vec::<Vec<f32>>::with_capacity(texts.len());
    for batch in texts.chunks(MAX_BATCH_SIZE) {
        let received = embed_batch_over(
            connection,
            url,
            &config.embedding_model,
            batch,
            config.timeout_secs,
        )?;
        if let (Some(previous), Some(first)) = (vectors.first(), received.first())
            && previous.len() != first.len()
        {
            return Err(format!(
                "Embedding width changed across batches from {} to {}",
                previous.len(),
                first.len()
            ));
        }
        vectors.extend(received);
    }
    Ok(vectors)
}

/// The agent one caller keeps for its embedding server, with its open
/// connections (0761). Every request is still authorized on its own.
#[derive(Default)]
pub(crate) struct EmbedConnection {
    /// The agent of the next request, from a passed probe until a request fails.
    kept: Mutex<Option<KeptAgent>>,
}

#[derive(Clone)]
struct KeptAgent {
    /// Tells it from the agents before and after it.
    id: uuid::Uuid,
    origin: String,
    agent: ureq::Agent,
}

impl EmbedConnection {
    fn slot(&self) -> MutexGuard<'_, Option<KeptAgent>> {
        self.kept
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn forget_all(&self) {
        *self.slot() = None;
    }

    /// Forget the agent of a failed request, but not one that another thread
    /// has put in its place since.
    fn forget(&self, failed: uuid::Uuid) {
        let mut slot = self.slot();
        if slot.as_ref().is_some_and(|kept| kept.id == failed) {
            *slot = None;
        }
    }

    /// The agent for `target` and whether the server was probed just now, or
    /// `None` when the probe fails. `new` asks for one without open connections.
    fn agent(
        &self,
        target: &egress::AuthorizedTarget,
        timeouts: ModelTimeouts,
        new: bool,
    ) -> Option<(KeptAgent, bool)> {
        let mut slot = self.slot();
        if slot
            .as_ref()
            .is_some_and(|kept| kept.origin != target.origin())
        {
            *slot = None;
        }
        if !new && let Some(kept) = slot.as_ref() {
            return Some((kept.clone(), false));
        }
        // CR3: Fast network probe to prevent 20s TCP hangs when model server is down.
        if !target.probe(Duration::from_millis(500)) {
            *slot = None;
            return None;
        }
        let made = KeptAgent {
            id: uuid::Uuid::new_v4(),
            origin: target.origin().to_string(),
            agent: target.kept_agent(timeouts),
        };
        // The agent of a repeat stays its own: through the slot another thread
        // could leave it an open connection.
        if !new {
            *slot = Some(made.clone());
        }
        Some((made, true))
    }
}

/// True when the connection ended with no answer. ureq reports an end inside
/// the response headers the same way; asking for an embedding again is harmless.
fn closed_unanswered(error: &ureq::Transport) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
    error.kind() == ureq::ErrorKind::Io
        && std::error::Error::source(error)
            .and_then(|source| source.downcast_ref::<std::io::Error>())
            .is_some_and(|io| matches!(io.kind(), BrokenPipe | ConnectionAborted | ConnectionReset))
}

pub fn embed_batch(
    base_url: &str,
    model: &str,
    texts: &[&str],
    timeout_secs: u64,
) -> Result<Vec<Vec<f32>>, String> {
    embed_batch_over(
        &EmbedConnection::default(),
        base_url,
        model,
        texts,
        timeout_secs,
    )
}

fn embed_batch_over(
    connection: &EmbedConnection,
    base_url: &str,
    model: &str,
    texts: &[&str],
    timeout_secs: u64,
) -> Result<Vec<Vec<f32>>, String> {
    if base_url.is_empty() {
        return Ok(Vec::new());
    }
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    if texts.len() > MAX_BATCH_SIZE {
        return Err(format!(
            "Batch size {} exceeds maximum {MAX_BATCH_SIZE}",
            texts.len()
        ));
    }

    let url = format!("{base_url}/v1/embeddings");
    tracing::debug!("Using embedding origin: {}", egress::shown_origin(&url));

    let body = serde_json::json!({
        "model": model,
        "input": texts,
    });
    let timeouts = ModelTimeouts {
        connect: Some(Duration::from_secs(std::cmp::min(timeout_secs, 5))),
        read: Some(Duration::from_secs(timeout_secs)),
        write: Some(Duration::from_secs(30)),
    };
    let unreachable = || {
        format!(
            "Local embedding model server at {} is unreachable",
            egress::shown_origin(base_url)
        )
    };

    // Set for the one repeat after a kept connection turned out to be closed.
    let mut resent = false;
    let (response, used) = loop {
        let target =
            egress::authorize(&ModelTarget::model(base_url, EMBED_LABEL)).map_err(|refusal| {
                connection.forget_all();
                refusal.reason().to_string()
            })?;
        let (kept, probed) = connection
            .agent(&target, timeouts, resent)
            .ok_or_else(unreachable)?;

        let dials = egress::dials_on_this_thread();
        let sent = kept
            .agent
            .post(&url)
            // ureq drops the socket timeouts of a connection it keeps; a request
            // deadline puts the one for reading back.
            .timeout(Duration::from_secs(timeout_secs))
            .set("Content-Type", "application/json")
            .send_json_quiet(&body);
        if sent.is_err() {
            connection.forget(kept.id);
        }
        match sent {
            Ok(response) => break (response, kept.id),
            Err(ureq::Error::Status(code, response)) => {
                let msg = response.into_string().unwrap_or_default();
                return Err(if code == 400 && msg.contains("pooling type none") {
                    "Embedding server returned 400: Model is using 'pooling type none'. \
                         To use embeddings, start llama-server with --embedding or --pooling flags."
                        .to_string()
                } else {
                    format!(
                        "Embedding server returned {code}: {}",
                        msg.chars().take(200).collect::<String>()
                    )
                });
            }
            Err(ureq::Error::Transport(inner)) => {
                let reused = egress::dials_on_this_thread() == dials;
                if reused && !resent && closed_unanswered(&inner) {
                    resent = true;
                    continue;
                }
                // Without a probe before it, a dead server shows up here.
                if !probed
                    && inner.kind() == ureq::ErrorKind::ConnectionFailed
                    && !target.probe(Duration::from_millis(500))
                {
                    return Err(unreachable());
                }
                return Err(format!(
                    "Embedding server unreachable: {}",
                    egress::transport_reason(&inner)
                ));
            }
        }
    };

    // 0614 P6: model POSTs follow no redirect.
    egress::refuse_redirect(EMBED_LABEL, response.status())
        .inspect_err(|_| connection.forget(used))?;
    // Reads the body to its end, which hands the connection back to the agent.
    response
        .into_json::<serde_json::Value>()
        .map_err(|e| format!("Failed to parse embedding response: {e}"))
        .and_then(|value| decode_embeddings(&value, texts.len()))
        .inspect_err(|_| connection.forget(used))
}

fn decode_embeddings(value: &serde_json::Value, inputs: usize) -> Result<Vec<Vec<f32>>, String> {
    let data = value["data"]
        .as_array()
        .ok_or_else(|| "Embedding response missing 'data' array".to_string())?;
    if data.len() != inputs {
        return Err(format!(
            "Embedding backend returned {} vectors for {inputs} texts",
            data.len()
        ));
    }
    let indexed = data.first().is_some_and(|item| item.get("index").is_some());
    let mut results = vec![None; inputs];
    let mut width = None;
    for (position, item) in data.iter().enumerate() {
        let index = match item.get("index") {
            Some(value) if indexed => value
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .filter(|&index| index < inputs)
                .ok_or_else(|| format!("Invalid embedding index at response item {position}"))?,
            None if !indexed => position,
            _ => return Err("Embedding response mixes indexed and indexless items".to_string()),
        };
        if results[index].is_some() {
            return Err(format!("Duplicate embedding index {index}"));
        }

        let embedding = item["embedding"]
            .as_array()
            .ok_or_else(|| "Missing 'embedding' array in response data item".to_string())?;
        if embedding.is_empty() || *width.get_or_insert(embedding.len()) != embedding.len() {
            return Err(
                "Embedding response contains an empty or inconsistent vector width".to_string(),
            );
        }

        let floats: Vec<f32> = embedding
            .iter()
            .map(|v| {
                v.as_f64()
                    .map(|f| f as f32)
                    .filter(|f| f.is_finite())
                    .ok_or_else(|| "Invalid numeric value in embedding array".to_string())
            })
            .collect::<Result<Vec<f32>, String>>()?;

        results[index] = Some(floats);
    }

    results
        .into_iter()
        .enumerate()
        .map(|(index, vector)| vector.ok_or_else(|| format!("Missing embedding index {index}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::LocalModelConfig;
    use httpmock::prelude::*;

    #[test]
    fn test_dimensions_new_active() {
        let d = Dimensions::new(768);
        assert_eq!(d.dimensions, 768);
        assert!(d.active);

        let d = Dimensions::new(0);
        assert_eq!(d.dimensions, 0);
        assert!(!d.active);
    }

    #[test]
    fn embeddings_follow_input_order_for_indexed_and_indexless_providers() {
        let indexed = serde_json::json!({"data": [
            {"index": 1, "embedding": [3.0, 4.0]},
            {"index": 0, "embedding": [1.0, 2.0]}
        ]});
        let indexless = serde_json::json!({"data": [
            {"embedding": [1.0, 2.0]}, {"embedding": [3.0, 4.0]}
        ]});
        for response in [indexed, indexless] {
            assert_eq!(
                decode_embeddings(&response, 2).unwrap(),
                vec![vec![1.0, 2.0], vec![3.0, 4.0]]
            );
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn embedding_width_must_match_across_requests() {
        let server = MockServer::start();
        server.mock(|when, then| {
            let first_inputs = vec!["first"; MAX_BATCH_SIZE];
            when.method(httpmock::Method::POST)
                .path("/v1/embeddings")
                .json_body(serde_json::json!({"model": "test-model", "input": first_inputs}));
            let vectors = vec![serde_json::json!({"embedding": [1.0, 2.0]}); MAX_BATCH_SIZE];
            then.status(200)
                .json_body(serde_json::json!({"data": vectors}));
        });
        server.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .path("/v1/embeddings")
                .json_body(serde_json::json!({"model": "test-model", "input": ["last"]}));
            then.status(200)
                .json_body(serde_json::json!({"data": [{"embedding": [1.0]}]}));
        });
        let config = LocalModelConfig {
            embedding_url: Some(server.base_url()),
            embedding_model: "test-model".to_string(),
            timeout_secs: 5,
            ..LocalModelConfig::default()
        };
        let mut texts = vec!["first"; MAX_BATCH_SIZE];
        texts.push("last");
        assert!(
            embed_inputs(&EmbedConnection::default(), &config, &texts)
                .unwrap_err()
                .contains("Embedding width changed across batches")
        );
    }

    #[test]
    fn ambiguous_or_malformed_embedding_batches_are_rejected() {
        let valid = serde_json::json!({"index": 0, "embedding": [1.0, 2.0]});
        let invalid_second_items = [
            serde_json::json!({"embedding": [1.0, 2.0]}),
            serde_json::json!({"index": 0, "embedding": [1.0, 2.0]}),
            serde_json::json!({"index": 2, "embedding": [1.0, 2.0]}),
            serde_json::json!({"index": null, "embedding": [1.0, 2.0]}),
            serde_json::json!({"index": 1, "embedding": []}),
            serde_json::json!({"index": 1, "embedding": [1.0]}),
            serde_json::json!({"index": 1, "embedding": [1.0, 1e40]}),
        ];
        assert!(decode_embeddings(&serde_json::json!({"data": [&valid]}), 2).is_err());
        for invalid in invalid_second_items {
            assert!(
                decode_embeddings(&serde_json::json!({"data": [&valid, &invalid]}), 2).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn multibyte_chunks_respect_the_byte_cap_and_advance() {
        let text = "élan🌿東京".repeat(310);
        let chunks = text_chunks(&text, 2000);
        assert!(chunks.len() > 1);
        assert!(
            chunks
                .iter()
                .all(|part| !part.is_empty() && part.len() <= 2000)
        );
        assert_eq!(chunks[0].as_ptr(), text.as_ptr());
        assert!(
            chunks
                .windows(2)
                .all(|pair| pair[0].as_ptr() < pair[1].as_ptr())
        );
        assert!(text.ends_with(chunks.last().unwrap()));
        assert_eq!(text_chunks("🌿🌱", 4), ["🌿", "🌱"]);
    }

    #[test]
    fn embedding_endpoint_ignores_blank_overrides() {
        let mut config = LocalModelConfig {
            base_url: " http://localhost:8081 ".to_string(),
            embedding_url: Some(" \t".to_string()),
            ..LocalModelConfig::default()
        };
        assert_eq!(
            embedding_endpoint_url(&config),
            Some("http://localhost:8081")
        );
        config.base_url.clear();
        assert!(!is_embedding_backend_configured(&config));
        config.embedding_url = Some(" http://localhost:8083 ".to_string());
        assert_eq!(
            embedding_endpoint_url(&config),
            Some("http://localhost:8083")
        );
    }

    #[test]
    fn test_check_local_model_empty_url() {
        let config = LocalModelConfig::default();
        let result = check_local_model(&config).unwrap();
        assert!(!result.active);
        assert_eq!(result.dimensions, 0);
    }

    #[test]
    fn is_embedding_backend_configured_false_for_default() {
        assert!(!is_embedding_backend_configured(
            &LocalModelConfig::default()
        ));
    }

    #[test]
    fn is_embedding_backend_configured_false_for_model_name_only() {
        let config = LocalModelConfig {
            embedding_model: "nomic-embed-text".to_string(),
            base_url: String::new(),
            embedding_url: None,
            ..Default::default()
        };
        assert!(!is_embedding_backend_configured(&config));
    }

    #[test]
    #[serial_test::serial(env)]
    fn is_embedding_backend_configured_true_for_base_url() {
        let config = LocalModelConfig {
            base_url: "http://127.0.0.1:8083".to_string(),
            ..Default::default()
        };
        assert!(is_embedding_backend_configured(&config));
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_check_local_model_unreachable() {
        let config = LocalModelConfig {
            base_url: "http://127.0.0.1:1".to_string(),
            embedding_url: None,
            generation_url: None,
            embedding_model: "test-model".to_string(),
            timeout_secs: 1,
            ..LocalModelConfig::default()
        };
        let start = std::time::Instant::now();
        let result = check_local_model(&config);
        assert!(result.is_err());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "TCP-closed embed probe must fail in <1s, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn check_local_model_http_fail_does_not_emit_error() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tracing::Level;
        use tracing_subscriber::Layer;
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;

        struct ErrorFlag(std::sync::Arc<AtomicBool>);
        impl<S: tracing::Subscriber> Layer<S> for ErrorFlag {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _ctx: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if *event.metadata().level() == Level::ERROR {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
        }

        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(500)
                .header("Content-Type", "application/json")
                .body("nope");
        });

        let saw_error = std::sync::Arc::new(AtomicBool::new(false));
        let _guard = tracing_subscriber::registry()
            .with(ErrorFlag(std::sync::Arc::clone(&saw_error)))
            .set_default();

        let config = LocalModelConfig {
            base_url: server.base_url(),
            embedding_url: None,
            generation_url: None,
            embedding_model: "test-model".to_string(),
            timeout_secs: 1,
            ..LocalModelConfig::default()
        };
        let result = check_local_model(&config);
        assert!(result.is_err(), "HTTP 500 probe must be Err");
        assert!(
            !saw_error.load(Ordering::SeqCst),
            "optional embed probe miss must not emit ERROR"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn optional_embed_tcp_down_uses_embedding_url_not_completions_base() {
        let config = LocalModelConfig {
            base_url: "http://127.0.0.1:9".to_string(),
            embedding_url: Some("http://127.0.0.1:1".to_string()),
            generation_url: None,
            embedding_model: "test-model".to_string(),
            timeout_secs: 1,
            ..LocalModelConfig::default()
        };
        assert_eq!(embedding_endpoint_url(&config), Some("http://127.0.0.1:1"));
        assert!(optional_embed_tcp_down(&config));
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_long_text_short_delegates_to_batch() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(200)
                .header("Content-Type", "application/json")
                .json_body(serde_json::json!({
                    "data": [
                        {"embedding": [0.1, 0.2, 0.3]}
                    ]
                }));
        });

        let config = LocalModelConfig {
            base_url: server.base_url(),
            embedding_url: None,
            generation_url: None,
            embedding_model: "test-model".to_string(),
            context_window: 8192,
            timeout_secs: 30,
            ..LocalModelConfig::default()
        };

        let result = embed_long_text(&config, "hello world").unwrap();
        assert_eq!(result.len(), 3);
        assert!((result[0] - 0.1).abs() < 1e-6);
        assert!((result[1] - 0.2).abs() < 1e-6);
        assert!((result[2] - 0.3).abs() < 1e-6);
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_long_text_long_text_chunked_and_pooled() {
        let server = MockServer::start();

        let mock = server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(200)
                .header("Content-Type", "application/json")
                .json_body(serde_json::json!({
                    "data": [
                        {"embedding": [1.0, 0.0]},
                        {"embedding": [0.0, 1.0]}
                    ]
                }));
        });

        // context_window=4 => max_chars=16. Text of 17 chars produces 2 chunks
        // (step=1 when overlap > max_chars). Both chunks fit in one batch.
        let config = LocalModelConfig {
            base_url: server.base_url(),
            embedding_url: None,
            generation_url: None,
            embedding_model: "test-model".to_string(),
            context_window: 4,
            timeout_secs: 30,
            ..LocalModelConfig::default()
        };

        let result = embed_long_text(&config, &"a".repeat(17)).unwrap();
        assert_eq!(result.len(), 2);
        // Mean-pool of [1.0, 0.0] and [0.0, 1.0] = [0.5, 0.5]
        assert!((result[0] - 0.5).abs() < 1e-6);
        assert!((result[1] - 0.5).abs() < 1e-6);
        mock.assert();
    }

    #[test]
    fn test_embed_batch_empty_url_returns_empty() {
        let result = embed_batch("", "model", &["hello"], 30).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_batch_empty_texts_returns_empty() {
        let result = embed_batch("http://localhost:1234", "model", &[], 30).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_batch_exceeds_max_batch() {
        let texts: Vec<String> = (0..=MAX_BATCH_SIZE).map(|i| format!("text{i}")).collect();
        let refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
        let result = embed_batch("http://localhost:1234", "model", &refs, 30);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("exceeds maximum"));
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_batch_success() {
        let server = MockServer::start();

        let mock = server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(200)
                .header("Content-Type", "application/json")
                .json_body(serde_json::json!({
                    "data": [
                        {"embedding": [0.1, 0.2, 0.3]},
                        {"embedding": [0.4, 0.5, 0.6]}
                    ]
                }));
        });

        let result =
            embed_batch(&server.base_url(), "test-model", &["hello", "world"], 30).unwrap();
        mock.assert();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0], vec![0.1_f32, 0.2, 0.3]);
        assert_eq!(result[1], vec![0.4_f32, 0.5, 0.6]);
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_batch_server_error() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(503).body("Service Unavailable");
        });

        let result = embed_batch(&server.base_url(), "test-model", &["hello"], 30);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("503"));
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_batch_connection_refused() {
        let result = embed_batch("http://127.0.0.1:1", "model", &["hello"], 1);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("unreachable"));
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_embed_batch_pooling_none_error() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(400).body("the served model is using pooling type none, which is not compatible with OpenAI embeddings.");
        });

        let result = embed_batch(&server.base_url(), "test-model", &["hello"], 30);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.contains("pooling type none"));
        assert!(err.contains("--embedding or --pooling"));
    }
}

/// 0614 PR-1 (D2): embeddings under `LEDGERFUL_NO_NETWORK`.
#[cfg(test)]
mod no_network_d2_tests {
    use super::*;
    use crate::test_support::conn_probe::ConnProbe;
    use crate::util::network::NO_NETWORK_ENV;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    const NO_NETWORK_MSG: &str = "Model network access is disabled by LEDGERFUL_NO_NETWORK.";

    fn embed_config(url: &str) -> LocalModelConfig {
        LocalModelConfig {
            base_url: String::new(),
            embedding_url: Some(url.to_string()),
            embedding_model: "embed-test".to_string(),
            timeout_secs: 5,
            ..LocalModelConfig::default()
        }
    }

    /// DoD-5 (RED on message): `check_local_model` names the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_check_local_model_reports_reason() {
        let probe = ConnProbe::serve_model();
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");
        let result = check_local_model(&embed_config(&probe.url()));
        assert_eq!(probe.accepts(), 0, "embedding probe connected: {result:?}");
        assert_eq!(
            result.map(|d| d.dimensions),
            Err(NO_NETWORK_MSG.to_string())
        );
    }

    /// DoD-5 (RED on message): `embed_batch` names the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_embed_batch_reports_reason() {
        let probe = ConnProbe::serve_model();
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");
        let result = embed_batch(&probe.url(), "embed-test", &["x"], 5);
        assert_eq!(probe.accepts(), 0, "embed_batch connected: {result:?}");
        assert_eq!(result, Err(NO_NETWORK_MSG.to_string()));
    }

    /// DoD-5 (CONTROL): with the flag unset `embed_batch` reaches the server.
    #[test]
    #[serial_test::serial(env)]
    fn flag_unset_embed_reaches_listener() {
        let probe = ConnProbe::serve_model();
        let _flag = TempEnv::remove(NO_NETWORK_ENV);
        let result = embed_batch(&probe.url(), "embed-test", &["x"], 5);
        assert!(probe.accepts() >= 1, "embed_batch not sent: {result:?}");
        assert_eq!(result, Ok(vec![vec![0.25, 0.5, 0.75]]));
    }

    /// DoD-5 (CONTROL): optional embed callers skip with zero connections.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_optional_embed_skips_zero_connections() {
        let probe = ConnProbe::serve_model();
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");
        assert!(optional_embed_tcp_down(&embed_config(&probe.url())));
        assert_eq!(probe.accepts(), 0);
    }
}

/// 0761: one kept connection for many requests.
#[cfg(test)]
mod kept_connection_tests {
    use super::*;
    use crate::semantic::embedder::SemanticEmbedder;
    use crate::util::network::NO_NETWORK_ENV;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::JoinHandle;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    /// What the server does with the requests of one connection.
    #[derive(Clone, Copy)]
    enum Answer {
        /// Answer each with a `Content-Length`.
        Every,
        /// Answer each in chunks.
        Chunked,
        /// Answer the first, say `Connection: close`, and close.
        SayClose,
        /// Answer the first; read the second and close without a word.
        CloseOnSecond,
        /// Answer the first; read the second and never answer it.
        HangOnSecond,
        /// Read the first and close without a word.
        Never,
    }

    #[derive(Default)]
    struct Seen {
        accepts: AtomicUsize,
        /// Connections that carried at least one request.
        used: AtomicUsize,
        requests: AtomicUsize,
        stop: AtomicBool,
        open: Mutex<Vec<TcpStream>>,
    }

    struct Server {
        url: String,
        seen: Arc<Seen>,
        accepting: Option<JoinHandle<()>>,
    }

    impl Server {
        fn start(answer: Answer) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Seen::default());
            let shared = Arc::clone(&seen);
            let accepting = std::thread::spawn(move || {
                while !shared.stop.load(Ordering::SeqCst) {
                    let Ok((stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    shared.accepts.fetch_add(1, Ordering::SeqCst);
                    stream.set_nonblocking(false).unwrap();
                    shared
                        .open
                        .lock()
                        .unwrap()
                        .push(stream.try_clone().unwrap());
                    let seen = Arc::clone(&shared);
                    std::thread::spawn(move || serve(stream, answer, &seen));
                }
            });
            Self {
                url,
                seen,
                accepting: Some(accepting),
            }
        }

        /// Stop listening and close every connection.
        fn die(&mut self) {
            self.seen.stop.store(true, Ordering::SeqCst);
            if let Some(accepting) = self.accepting.take() {
                accepting.join().unwrap();
            }
            for stream in self.seen.open.lock().unwrap().drain(..) {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }

        fn accepts(&self) -> usize {
            self.seen.accepts.load(Ordering::SeqCst)
        }

        fn used(&self) -> usize {
            self.seen.used.load(Ordering::SeqCst)
        }

        fn requests(&self) -> usize {
            self.seen.requests.load(Ordering::SeqCst)
        }

        fn config(&self) -> LocalModelConfig {
            LocalModelConfig {
                base_url: String::new(),
                embedding_url: Some(self.url.clone()),
                embedding_model: "embed-test".to_string(),
                timeout_secs: 5,
                ..LocalModelConfig::default()
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.die();
        }
    }

    /// Read one request whole; false when the client has closed.
    fn read_request(reader: &mut BufReader<TcpStream>) -> bool {
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                return false;
            }
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        reader.read_exact(&mut vec![0; length]).is_ok()
    }

    fn serve(stream: TcpStream, answer: Answer, seen: &Seen) {
        const BODY: &str = r#"{"data":[{"embedding":[1.0,2.0]}]}"#;
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut number = 0;
        while read_request(&mut reader) {
            number += 1;
            if number == 1 {
                seen.used.fetch_add(1, Ordering::SeqCst);
            }
            seen.requests.fetch_add(1, Ordering::SeqCst);
            match answer {
                Answer::Never => break,
                Answer::CloseOnSecond if number == 2 => break,
                Answer::HangOnSecond if number == 2 => {
                    let _ = reader.read(&mut [0; 1]);
                    break;
                }
                _ => {}
            }
            let response = match answer {
                Answer::Chunked => format!(
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{BODY}\r\n0\r\n\r\n",
                    BODY.len()
                ),
                Answer::SayClose => format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{BODY}",
                    BODY.len()
                ),
                _ => format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{BODY}",
                    BODY.len()
                ),
            };
            if writer.write_all(response.as_bytes()).is_err() {
                break;
            }
            if matches!(answer, Answer::SayClose) {
                break;
            }
        }
        // `Seen::open` holds another handle, so dropping would not close.
        let _ = writer.shutdown(Shutdown::Both);
    }

    fn send(connection: &EmbedConnection, url: &str) -> Result<Vec<Vec<f32>>, String> {
        embed_batch_over(connection, url, "embed-test", &["x"], 5)
    }

    #[test]
    #[serial_test::serial(env)]
    fn requests_at_a_time_share_that_many_connections() {
        const AT_A_TIME: usize = 4;
        for answer in [Answer::Every, Answer::Chunked] {
            let server = Server::start(answer);
            let embedder = SemanticEmbedder::new(server.config());
            std::thread::scope(|scope| {
                for _ in 0..AT_A_TIME {
                    scope.spawn(|| {
                        for _ in 0..10 {
                            embedder.embed_batch(&["x"]).unwrap();
                        }
                    });
                }
            });
            assert_eq!(server.requests(), 40);
            assert!(server.used() <= AT_A_TIME, "{}", server.used());
            // The one extra is the probe.
            assert!(server.accepts() <= AT_A_TIME + 1, "{}", server.accepts());
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn requests_in_turn_use_one_connection_after_the_probe() {
        let server = Server::start(Answer::Every);
        let embedder = SemanticEmbedder::new(server.config());
        for _ in 0..3 {
            embedder.embed_batch(&["x"]).unwrap();
            embedder.embed("x").unwrap();
        }
        assert_eq!(server.requests(), 6);
        assert_eq!(server.used(), 1);
        assert_eq!(server.accepts(), 2);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_server_that_says_close_after_each_answer_works() {
        let server = Server::start(Answer::SayClose);
        let connection = EmbedConnection::default();
        for _ in 0..3 {
            assert_eq!(send(&connection, &server.url), Ok(vec![vec![1.0, 2.0]]));
        }
        assert_eq!(server.requests(), 3);
        assert_eq!(server.used(), 3);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_kept_connection_closed_without_answer_is_repeated_once() {
        let server = Server::start(Answer::CloseOnSecond);
        let connection = EmbedConnection::default();
        for _ in 0..2 {
            assert_eq!(send(&connection, &server.url), Ok(vec![vec![1.0, 2.0]]));
        }
        assert_eq!(server.requests(), 3);
        assert_eq!(server.used(), 2);
    }

    #[test]
    #[serial_test::serial(env)]
    fn requests_at_a_time_survive_a_server_that_closes_kept_connections() {
        let server = Server::start(Answer::CloseOnSecond);
        let connection = EmbedConnection::default();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..10 {
                        assert_eq!(send(&connection, &server.url), Ok(vec![vec![1.0, 2.0]]));
                    }
                });
            }
        });
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_failed_request_forgets_only_its_own_agent() {
        let server = Server::start(Answer::Every);
        let target = egress::authorize(&ModelTarget::model(&server.url, EMBED_LABEL))
            .map_err(|refusal| refusal.reason().to_string())
            .unwrap();
        let connection = EmbedConnection::default();
        let agent = |new| {
            let timeouts = ModelTimeouts {
                connect: None,
                read: None,
                write: None,
            };
            connection.agent(&target, timeouts, new).unwrap().0.id
        };
        let first = agent(false);
        // The repeat of another thread gets its own and leaves this one.
        let repeat = agent(true);
        assert_ne!(repeat, first);
        connection.forget(repeat);
        assert_eq!(agent(false), first);
        connection.forget(first);
        agent(true);
        assert!(connection.slot().is_none());
        assert_ne!(agent(false), first);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_new_connection_closed_without_answer_is_not_repeated() {
        let server = Server::start(Answer::Never);
        let error = send(&EmbedConnection::default(), &server.url).unwrap_err();
        assert!(
            error.starts_with("Embedding server unreachable:"),
            "{error}"
        );
        assert_eq!(server.requests(), 1);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_silent_kept_connection_times_out_without_a_repeat() {
        let server = Server::start(Answer::HangOnSecond);
        let connection = EmbedConnection::default();
        send(&connection, &server.url).unwrap();
        let error = send(&connection, &server.url).unwrap_err();
        assert!(
            error.starts_with("Embedding server unreachable:"),
            "{error}"
        );
        assert_eq!(server.requests(), 2);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_server_that_dies_between_requests_is_reported_unreachable() {
        let mut server = Server::start(Answer::Every);
        let connection = EmbedConnection::default();
        send(&connection, &server.url).unwrap();
        server.die();
        // Once without a probe before the request, once with it.
        for _ in 0..2 {
            let error = send(&connection, &server.url).unwrap_err();
            assert!(error.ends_with("is unreachable"), "{error}");
        }
        assert_eq!(server.requests(), 1);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_refusal_after_a_success_sends_nothing_and_drops_the_agent() {
        let server = Server::start(Answer::Every);
        let connection = EmbedConnection::default();
        send(&connection, &server.url).unwrap();
        let accepts = server.accepts();

        let error = send(&connection, "http://192.0.2.1:9").unwrap_err();
        assert!(error.contains("not authorized"), "{error}");
        assert!(connection.slot().is_none());

        send(&connection, &server.url).unwrap();
        let accepts_again = server.accepts();
        assert!(accepts_again > accepts, "a refused agent was used again");

        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");
        assert_eq!(
            send(&connection, &server.url),
            Err("Model network access is disabled by LEDGERFUL_NO_NETWORK.".to_string())
        );
        assert!(connection.slot().is_none());
        assert_eq!(server.requests(), 2);
        assert_eq!(server.accepts(), accepts_again);
    }
}
