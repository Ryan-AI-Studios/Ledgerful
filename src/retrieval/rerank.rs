use crate::local_model::egress::QuietSend;
use crate::retrieval::query::RetrievedChunk;
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Deserialize)]
struct RerankResponse {
    results: Vec<RerankResult>,
}

#[derive(Debug, Deserialize)]
struct RerankResult {
    index: usize,
    relevance_score: f32,
}

pub fn rerank(
    base_url: &str,
    model: &str,
    query: &str,
    mut chunks: Vec<RetrievedChunk>,
    timeout_secs: u64,
) -> Vec<RetrievedChunk> {
    if model.is_empty() {
        return chunks;
    }
    if chunks.is_empty() {
        return chunks;
    }

    // 0614 D2: optional path — keep the chunks unranked and say why.
    let target = match crate::local_model::egress::authorize(
        &crate::local_model::egress::ModelTarget::model(base_url, "Reranker"),
    ) {
        Ok(target) => target,
        Err(refusal) => {
            tracing::warn!("Reranker skipped: {}", refusal.reason());
            return chunks;
        }
    };

    let url = format!("{base_url}/v1/rerank");

    let documents: Vec<&str> = chunks.iter().map(|c| c.content.as_str()).collect();

    let body = serde_json::json!({
        "model": model,
        "query": query,
        "documents": documents,
    });

    let agent = target.agent(crate::local_model::egress::ModelTimeouts {
        connect: None,
        read: Some(Duration::from_secs(timeout_secs)),
        write: Some(Duration::from_secs(30)),
    });

    let response = match agent
        .post(&url)
        .set("Content-Type", "application/json")
        .send_json_quiet(&body)
    {
        Ok(resp) if (300..400).contains(&resp.status()) => {
            // 0614 P6: model POSTs follow no redirect.
            tracing::warn!("Reranker call failed: Reranker redirect refused");
            return chunks;
        }
        Ok(resp) => resp,
        Err(e) => {
            let msg = match e {
                ureq::Error::Status(code, response) => {
                    let body = response.into_string().unwrap_or_default();
                    format!(
                        "Reranker returned {code}: {}",
                        body.chars().take(200).collect::<String>()
                    )
                }
                ureq::Error::Transport(inner) => {
                    format!(
                        "Reranker server unreachable: {}",
                        crate::local_model::egress::transport_reason(&inner)
                    )
                }
            };
            tracing::warn!("Reranker call failed: {msg}");
            return chunks;
        }
    };

    let parsed: RerankResponse = match response.into_json() {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("Failed to parse reranker response: {e}");
            return chunks;
        }
    };

    // Build index -> relevance_score map
    let mut score_map: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
    for result in &parsed.results {
        score_map.insert(result.index, result.relevance_score);
    }

    // Assign rerank scores, falling back to existing similarity if not in result
    for (i, chunk) in chunks.iter_mut().enumerate() {
        if let Some(&score) = score_map.get(&i) {
            chunk.similarity = score;
        }
    }

    // Sort descending by new similarity
    chunks.sort_unstable_by(|a, b| {
        b.similarity
            .partial_cmp(&a.similarity)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.entity_id.cmp(&b.entity_id))
    });

    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;

    fn make_chunks() -> Vec<RetrievedChunk> {
        vec![
            RetrievedChunk {
                entity_id: "a::0".to_string(),
                similarity: 0.8,
                content: "Content A".to_string(),
                heading: Some("A".to_string()),
                file_path: "docs/a.md".to_string(),
            },
            RetrievedChunk {
                entity_id: "b::0".to_string(),
                similarity: 0.6,
                content: "Content B".to_string(),
                heading: Some("B".to_string()),
                file_path: "docs/b.md".to_string(),
            },
            RetrievedChunk {
                entity_id: "c::0".to_string(),
                similarity: 0.4,
                content: "Content C".to_string(),
                heading: Some("C".to_string()),
                file_path: "docs/c.md".to_string(),
            },
        ]
    }

    #[test]
    #[serial_test::serial(env)]
    fn rerank_empty_model_returns_original() {
        let chunks = make_chunks();
        let result = rerank("http://localhost:1234", "", "query", chunks.clone(), 10);
        assert_eq!(result, chunks);
    }

    #[test]
    #[serial_test::serial(env)]
    fn rerank_empty_chunks_returns_empty() {
        let result = rerank("http://localhost:1234", "model", "query", vec![], 10);
        assert!(result.is_empty());
    }

    #[test]
    #[serial_test::serial(env)]
    fn rerank_reorders_by_server_scores() {
        let server = MockServer::start();

        // Server returns reversed scores: c(0.99) > b(0.5) > a(0.1)
        server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/rerank");
            then.status(200)
                .header("Content-Type", "application/json")
                .json_body(serde_json::json!({
                    "results": [
                        {"index": 0, "relevance_score": 0.1},
                        {"index": 1, "relevance_score": 0.5},
                        {"index": 2, "relevance_score": 0.99}
                    ]
                }));
        });

        let chunks = make_chunks();
        let result = rerank(&server.base_url(), "test-reranker", "query", chunks, 10);

        assert_eq!(result.len(), 3);
        // Reordered: c (0.99) first, then b (0.5), then a (0.1)
        assert_eq!(result[0].entity_id, "c::0");
        assert!((result[0].similarity - 0.99).abs() < 1e-6);
        assert_eq!(result[1].entity_id, "b::0");
        assert!((result[1].similarity - 0.5).abs() < 1e-6);
        assert_eq!(result[2].entity_id, "a::0");
        assert!((result[2].similarity - 0.1).abs() < 1e-6);
    }

    #[test]
    #[serial_test::serial(env)]
    fn rerank_server_unreachable_returns_original() {
        let chunks = make_chunks();
        let result = rerank("http://127.0.0.1:1", "model", "query", chunks.clone(), 1);
        // Should return original chunks unmodified (cosine-scored fallback)
        assert_eq!(result.len(), 3);
        assert_eq!(result, chunks);
    }

    #[test]
    #[serial_test::serial(env)]
    fn rerank_server_error_returns_original() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/rerank");
            then.status(503).body("Service Unavailable");
        });

        let chunks = make_chunks();
        let result = rerank(&server.base_url(), "model", "query", chunks.clone(), 10);
        assert_eq!(result, chunks);
    }

    #[test]
    #[serial_test::serial(env)]
    fn rerank_missing_indices_fall_back_to_cosine() {
        let server = MockServer::start();

        // Only returns scores for indices 0 and 2, missing index 1
        server.mock(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/rerank");
            then.status(200)
                .header("Content-Type", "application/json")
                .json_body(serde_json::json!({
                    "results": [
                        {"index": 0, "relevance_score": 0.95},
                        {"index": 2, "relevance_score": 0.7}
                    ]
                }));
        });

        let chunks = make_chunks();
        let result = rerank(&server.base_url(), "model", "query", chunks, 10);

        assert_eq!(result.len(), 3);
        // Index 0 keeps 0.95, index 2 keeps 0.7, index 1 keeps original 0.6
        // Sorted: 0.95 (a) > 0.7 (c) > 0.6 (b)
        assert_eq!(result[0].entity_id, "a::0");
        assert_eq!(result[1].entity_id, "c::0");
        assert_eq!(result[2].entity_id, "b::0");
    }
}

/// 0614 PR-1 (D2): rerank under `LEDGERFUL_NO_NETWORK`.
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

    fn chunks() -> Vec<RetrievedChunk> {
        ["a", "b", "c"]
            .iter()
            .zip([0.8_f32, 0.6, 0.4])
            .map(|(id, similarity)| RetrievedChunk {
                entity_id: format!("{id}::0"),
                similarity,
                content: format!("Content {id}"),
                heading: None,
                file_path: format!("docs/{id}.md"),
            })
            .collect()
    }

    fn ids(chunks: &[RetrievedChunk]) -> Vec<String> {
        chunks.iter().map(|c| c.entity_id.clone()).collect()
    }

    /// DoD-5 (RED): rerank opens no connection and returns chunks unranked.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_rerank_zero_connections_unranked() {
        let probe = ConnProbe::serve_model();
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");
        let result = rerank(&probe.url(), "rerank-test", "q", chunks(), 5);
        assert_eq!(
            probe.accepts(),
            0,
            "rerank connected under LEDGERFUL_NO_NETWORK"
        );
        assert_eq!(ids(&result), vec!["a::0", "b::0", "c::0"]);
    }

    /// DoD-5 (CONTROL): with the flag unset rerank reaches the server and reorders.
    #[test]
    #[serial_test::serial(env)]
    fn flag_unset_rerank_reaches_listener() {
        let probe = ConnProbe::serve_model();
        let _flag = TempEnv::remove(NO_NETWORK_ENV);
        let result = rerank(&probe.url(), "rerank-test", "q", chunks(), 5);
        assert!(probe.accepts() >= 1, "rerank not sent");
        assert_eq!(ids(&result), vec!["b::0", "c::0", "a::0"]);
    }
}
