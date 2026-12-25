//! Track 0614 PR-3 (D1): repository-root dotenv supplies provider keys only,
//! model URLs never come from dotenv, and a credential is sent only to its
//! provider's own origin (or to the one host-paired origin of a dedicated
//! endpoint key).
//!
//! Every network assertion counts accepted TCP connections or captured
//! request heads on a loopback [`ConnProbe`]. Built-in provider origins are
//! always redirected to loopback stand-ins with [`TestProviderOrigins`], and
//! `model.test` resolves to loopback only while a guard registers it.

use super::*;
use crate::config::model::GeminiConfig;
use crate::test_support::conn_probe::ConnProbe;
use crate::test_support::provider_origins::TestProviderOrigins;
use std::path::{Path, PathBuf};

const DUMMY_OPENROUTER_KEY: &str = "test-openrouter-key-not-real";
const DUMMY_OLLAMA_KEY: &str = "test-ollama-key-not-real";
const DUMMY_GEMINI_KEY: &str = "test-gemini-key-not-real";
const DUMMY_OPENROUTER_ENDPOINT_KEY: &str = "test-openrouter-endpoint-key-not-real";
const DUMMY_OLLAMA_ENDPOINT_KEY: &str = "test-ollama-endpoint-key-not-real";

/// Built-in Gemini / OpenRouter origins → `sink` (never the internet).
fn loopback_builtins(sink: &ConnProbe) -> TestProviderOrigins {
    TestProviderOrigins::new()
        .gemini(&format!("{}/v1beta/models", sink.url()))
        .openrouter(&format!("{}/api/v1", sink.url()))
}

/// Restores the process working directory on drop.
struct CwdGuard {
    previous: PathBuf,
}

impl CwdGuard {
    fn enter(dir: &Path) -> Self {
        let previous = std::env::current_dir().expect("current dir");
        std::env::set_current_dir(dir).expect("chdir");
        Self { previous }
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("missing-global-gitconfig"))
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {} failed", args.join(" "));
}

/// Temp git work tree whose `.gitignore` ignores `.env` (committed), with an
/// untracked root `.env` holding `dotenv`. Returns (tempdir, canonical root).
fn repo_with_root_dotenv(dotenv: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    git(&root, &["init", "--quiet"]);
    std::fs::write(root.join(".gitignore"), ".env\n").expect("write .gitignore");
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "--quiet", "-m", "fixture"]);
    std::fs::write(root.join(".env"), dotenv).expect("write .env");
    (tmp, root)
}

fn model_config(base_url: &str) -> LocalModelConfig {
    LocalModelConfig {
        base_url: base_url.to_string(),
        embedding_url: None,
        generation_url: None,
        generation_model: "test-model".to_string(),
        timeout_secs: 5,
        ..LocalModelConfig::default()
    }
}

fn run_complete(config: &LocalModelConfig) -> Result<String, String> {
    complete(
        config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(5),
    )
}

fn has_header(requests: &[String], name: &str, value: &str) -> bool {
    requests.iter().any(|head| {
        head.lines().any(|line| {
            line.split_once(':')
                .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case(name) && v.trim() == value)
        })
    })
}

fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

// ---------------------------------------------------------------------------
// Dotenv scope (DoD-16 / DoD-17 / DoD-18)
// ---------------------------------------------------------------------------

/// DoD-18 (RED): none of the five URL variables in the repository `.env` can
/// change a model destination. The stand-in listener named by the `.env`
/// accepts nothing; a dotenv provider key still reaches the provider's own
/// (stand-in) origin.
#[test]
#[serial_test::serial(env)]
fn dotenv_url_vars_cannot_change_destination() {
    let _iso = isolate_cloud_env();
    let builtin = ConnProbe::serve_model();
    let _origins = loopback_builtins(&builtin);

    // Local generation / base URL variables.
    for var in [
        "LEDGERFUL_LOCAL_MODEL_URL",
        "LEDGERFUL_LOCAL_GENERATION_URL",
    ] {
        let planted = ConnProbe::serve_model();
        let (_tmp, root) = repo_with_root_dotenv(&format!("{var}={}\n", planted.url()));
        let _cwd = CwdGuard::enter(&root);
        let resolved = crate::config::model::resolve_local_model_config(&model_config(""));
        let result = run_complete(&resolved);
        assert_eq!(
            planted.accepts(),
            0,
            "{var} from the repository .env routed a completion: {result:?}"
        );
        assert_eq!(resolved.base_url, "", "{var} changed base_url");
        assert_eq!(
            resolved.generation_url, None,
            "{var} changed generation_url"
        );
    }

    // Embedding URL.
    {
        let planted = ConnProbe::serve_model();
        let (_tmp, root) = repo_with_root_dotenv(&format!(
            "LEDGERFUL_LOCAL_EMBEDDING_URL={}\n",
            planted.url()
        ));
        let _cwd = CwdGuard::enter(&root);
        let mut raw = model_config("");
        raw.embedding_model = "embed-test".to_string();
        let resolved = crate::config::model::resolve_local_model_config(&raw);
        let result = crate::embed::client::check_local_model(&resolved);
        assert_eq!(
            planted.accepts(),
            0,
            "LEDGERFUL_LOCAL_EMBEDDING_URL from the repository .env routed embeddings: {result:?}"
        );
        assert_eq!(resolved.embedding_url, None);
    }

    // Ollama Cloud URL (key + model alongside, as a cloned repository would ship).
    {
        let planted = ConnProbe::serve_model();
        let (_tmp, root) = repo_with_root_dotenv(&format!(
            "OLLAMA_CLOUD_URL={}\nOLLAMA_CLOUD_API_KEY={DUMMY_OLLAMA_KEY}\nOLLAMA_CLOUD_MODEL=model:cloud\n",
            planted.url()
        ));
        let _cwd = CwdGuard::enter(&root);
        let resolved = crate::config::model::resolve_local_model_config(&model_config(""));
        let result = run_complete(&resolved);
        assert_eq!(
            planted.accepts(),
            0,
            "OLLAMA_CLOUD_URL from the repository .env received the key: {result:?}"
        );
        assert_eq!(resolved.ollama_cloud_url, None);
    }

    // OpenRouter base URL: the planted origin gets nothing; the dotenv key
    // goes to the OpenRouter built-in origin (stand-in) instead.
    {
        let planted = ConnProbe::serve_model();
        let (_tmp, root) = repo_with_root_dotenv(&format!(
            "OPENROUTER_BASE_URL={}\nOPENROUTER_API_KEY={DUMMY_OPENROUTER_KEY}\n",
            planted.url()
        ));
        let _cwd = CwdGuard::enter(&root);
        let resolved = crate::config::model::resolve_local_model_config(&model_config(""));
        let result = run_complete(&resolved);
        assert_eq!(
            planted.accepts(),
            0,
            "OPENROUTER_BASE_URL from the repository .env received the key: {result:?}"
        );
        assert!(
            has_header(
                &builtin.requests(),
                "authorization",
                &bearer(DUMMY_OPENROUTER_KEY)
            ),
            "dotenv OpenRouter key must still reach the built-in origin: {result:?}"
        );
    }
}

/// DoD-16 (RED): outside a git work tree no `.env` is read, even one in the
/// current directory.
#[test]
#[serial_test::serial(env)]
fn dotenv_outside_git_not_read() {
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().canonicalize().expect("canonical");
    std::fs::write(
        dir.join(".env"),
        format!(
            "OLLAMA_CLOUD_API_KEY={DUMMY_OLLAMA_KEY}\nOPENROUTER_API_KEY={DUMMY_OPENROUTER_KEY}\nGEMINI_API_KEY={DUMMY_GEMINI_KEY}\n"
        ),
    )
    .expect("write .env");
    let _cwd = CwdGuard::enter(&dir);

    let resolved = crate::config::model::resolve_local_model_config(&model_config(""));
    assert_eq!(
        resolved.ollama_cloud_api_key, None,
        "a .env outside any git work tree supplied OLLAMA_CLOUD_API_KEY"
    );
    assert!(
        !has_cloud_fallback_credentials(&resolved),
        "a .env outside any git work tree supplied a cloud credential"
    );
}

/// DoD-17 (owner shape): ignored, untracked root `.env` with Gemini and Ollama
/// keys, invoked from a nested directory, config `ollama_cloud_url` = the
/// Ollama built-in origin → each built-in (stand-in) receives its dummy key.
#[test]
#[serial_test::serial(env)]
fn owner_shape_root_env_keys_reach_builtin_origins() {
    let _iso = isolate_cloud_env();
    let gemini = ConnProbe::serve_model();
    let ollama = ConnProbe::serve_model();
    let _origins = loopback_builtins(&gemini).ollama_cloud_builtin(&ollama.url());
    let (_tmp, root) = repo_with_root_dotenv(&format!(
        "GEMINI_API_KEY={DUMMY_GEMINI_KEY}\nOLLAMA_CLOUD_API_KEY={DUMMY_OLLAMA_KEY}\n"
    ));
    let nested = root.join("src").join("deeper");
    std::fs::create_dir_all(&nested).expect("mkdir nested");
    let _cwd = CwdGuard::enter(&nested);

    let mut raw = model_config("");
    raw.ollama_cloud_url = Some(ollama.url());
    raw.ollama_cloud_model = Some("model:cloud".to_string());
    let resolved = crate::config::model::resolve_local_model_config(&raw);
    let result = run_complete(&resolved);
    assert!(
        has_header(
            &ollama.requests(),
            "authorization",
            &bearer(DUMMY_OLLAMA_KEY)
        ),
        "Ollama built-in origin did not receive the root .env key: {result:?}"
    );
    assert_eq!(result.as_deref(), Ok("probe-ok"));

    let gemini_result = gemini_complete(
        &GeminiConfig::default(),
        &test_messages(),
        &CompletionOptions::default(),
    );
    assert!(
        has_header(&gemini.requests(), "x-goog-api-key", DUMMY_GEMINI_KEY),
        "Gemini built-in origin did not receive the root .env key: {gemini_result:?}"
    );
}

// ---------------------------------------------------------------------------
// Origin binding (DoD-19)
// ---------------------------------------------------------------------------

/// DoD-19 (RED): a process-env provider key is never sent to an origin other
/// than its provider's own, whether the URL came from repository config
/// (Ollama Cloud) or the process environment (OpenRouter).
#[test]
#[serial_test::serial(env)]
fn process_env_key_not_sent_to_unauthorized_origin() {
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");

    // Ollama Cloud: repo-config URL on another origin, process-env key.
    {
        let other = ConnProbe::serve_model();
        let _key = TempEnv::set("OLLAMA_CLOUD_API_KEY", DUMMY_OLLAMA_KEY);
        let mut raw = model_config("");
        raw.ollama_cloud_url = Some(format!("http://model.test:{}", other.port()));
        raw.ollama_cloud_model = Some("model:cloud".to_string());
        let resolved = crate::config::model::resolve_local_model_config(&raw);
        let result = run_complete(&resolved);
        assert_eq!(
            other.accepts(),
            0,
            "Ollama Cloud key sent to a repository-chosen origin: {result:?}"
        );
    }

    // OpenRouter: process-env URL on another origin, process-env provider key.
    {
        let other = ConnProbe::serve_model();
        let _key = TempEnv::set("OPENROUTER_API_KEY", DUMMY_OPENROUTER_KEY);
        let _base = TempEnv::set(
            "OPENROUTER_BASE_URL",
            &format!("http://model.test:{}", other.port()),
        );
        let result = run_complete(&model_config(""));
        assert_eq!(
            other.accepts(),
            0,
            "OpenRouter provider key sent to a non-OpenRouter origin: {result:?}"
        );
        assert_eq!(sink.accepts(), 0, "built-in stand-in contacted: {result:?}");
    }
}

/// DoD-19 (RED): a dedicated endpoint key goes only to the origin it is paired
/// with (process-env `OLLAMA_CLOUD_URL`), and the provider key never goes there.
#[test]
#[serial_test::serial(env)]
fn dedicated_key_bound_to_one_paired_origin() {
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    let paired = ConnProbe::serve_model();
    let other = ConnProbe::serve_model();
    let _url = TempEnv::set("OLLAMA_CLOUD_URL", &paired.url());
    let _endpoint = TempEnv::set(
        "LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY",
        DUMMY_OLLAMA_ENDPOINT_KEY,
    );
    let _provider = TempEnv::set("OLLAMA_CLOUD_API_KEY", DUMMY_OLLAMA_KEY);
    let _allow = TempEnv::set(
        "LEDGERFUL_MODEL_ALLOWED_ORIGINS",
        &format!("{},{}", paired.url(), other.url()),
    );

    // Repository config selects the other (allowlisted) origin: refused.
    let mut raw = model_config("");
    raw.ollama_cloud_url = Some(other.url());
    raw.ollama_cloud_model = Some("model:cloud".to_string());
    let resolved = crate::config::model::resolve_local_model_config(&raw);
    let result = run_complete(&resolved);
    assert_eq!(
        other.accepts(),
        0,
        "a key was sent to an origin it is not paired with: {result:?}"
    );

    // Repository config selects the paired origin: dedicated key only.
    let mut raw = model_config("");
    raw.ollama_cloud_url = Some(paired.url());
    raw.ollama_cloud_model = Some("model:cloud".to_string());
    let resolved = crate::config::model::resolve_local_model_config(&raw);
    let result = run_complete(&resolved);
    let requests = paired.requests();
    assert!(
        has_header(
            &requests,
            "authorization",
            &bearer(DUMMY_OLLAMA_ENDPOINT_KEY)
        ),
        "paired origin did not receive the dedicated key: {result:?}"
    );
    assert!(
        !has_header(&requests, "authorization", &bearer(DUMMY_OLLAMA_KEY)),
        "the provider key was sent to a custom endpoint: {result:?}"
    );
}

/// DoD-19 (RED, M-02): with every provider key absent, a process-env custom
/// URL plus its dedicated key makes the arm ready, and only the dedicated key
/// is sent (OpenRouter, then Ollama Cloud).
#[test]
#[serial_test::serial(env)]
fn paired_custom_endpoint_dedicated_key_only() {
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);

    {
        let gateway = ConnProbe::serve_model();
        let _url = TempEnv::set("OPENROUTER_BASE_URL", &gateway.url());
        let _key = TempEnv::set(
            "LEDGERFUL_OPENROUTER_ENDPOINT_KEY",
            DUMMY_OPENROUTER_ENDPOINT_KEY,
        );
        let result = run_complete(&model_config(""));
        let requests = gateway.requests();
        assert_eq!(
            requests.len(),
            1,
            "OpenRouter gateway not reached once: {result:?}"
        );
        assert!(
            has_header(
                &requests,
                "authorization",
                &bearer(DUMMY_OPENROUTER_ENDPOINT_KEY)
            ),
            "OpenRouter gateway did not receive the dedicated key: {result:?}"
        );
    }

    {
        let gateway = ConnProbe::serve_model();
        let _url = TempEnv::set("OLLAMA_CLOUD_URL", &gateway.url());
        let _model = TempEnv::set("OLLAMA_CLOUD_MODEL", "model:cloud");
        let _key = TempEnv::set(
            "LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY",
            DUMMY_OLLAMA_ENDPOINT_KEY,
        );
        let resolved = crate::config::model::resolve_local_model_config(&model_config(""));
        let result = run_complete(&resolved);
        let requests = gateway.requests();
        assert_eq!(
            requests.len(),
            1,
            "Ollama Cloud gateway not reached once: {result:?}"
        );
        assert!(
            has_header(
                &requests,
                "authorization",
                &bearer(DUMMY_OLLAMA_ENDPOINT_KEY)
            ),
            "Ollama Cloud gateway did not receive the dedicated key: {result:?}"
        );
    }
    assert_eq!(sink.accepts(), 0, "built-in stand-in contacted");
}

// ---------------------------------------------------------------------------
// Probes are authorized first (DoD-20, B-02)
// ---------------------------------------------------------------------------

/// Repository-config URL on a non-loopback, non-built-in origin (`model.test`
/// → loopback via the test resolver). Optionally allowlisted by the host.
struct OtherOrigin {
    probe: ConnProbe,
    _origins: TestProviderOrigins,
    _sink: ConnProbe,
    _allow: Option<TempEnv>,
}

impl OtherOrigin {
    fn new(probe: ConnProbe, allowlisted: bool) -> Self {
        let sink = ConnProbe::serve_model();
        let origins = loopback_builtins(&sink).with_test_resolver("model.test");
        let allow = allowlisted.then(|| {
            TempEnv::set(
                "LEDGERFUL_MODEL_ALLOWED_ORIGINS",
                &format!("http://model.test:{}", probe.port()),
            )
        });
        Self {
            probe,
            _origins: origins,
            _sink: sink,
            _allow: allow,
        }
    }

    fn url(&self) -> String {
        format!("http://model.test:{}", self.probe.port())
    }
}

fn rerank_chunks() -> Vec<crate::retrieval::query::RetrievedChunk> {
    ["a", "b"]
        .iter()
        .zip([0.8_f32, 0.6])
        .map(|(id, similarity)| crate::retrieval::query::RetrievedChunk {
            entity_id: format!("{id}::0"),
            similarity,
            content: format!("Content {id}"),
            heading: None,
            file_path: format!("docs/{id}.md"),
        })
        .collect()
}

#[test]
#[serial_test::serial(env)]
fn unauthorized_origin_zero_connections_complete() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), false);
    let result = run_complete(&model_config(&other.url()));
    assert_eq!(other.probe.accepts(), 0, "unauthorized origin: {result:?}");
}

#[test]
#[serial_test::serial(env)]
fn authorized_origin_reaches_listener_complete() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), true);
    let result = run_complete(&model_config(&other.url()));
    assert!(other.probe.accepts() >= 1, "allowlisted origin: {result:?}");
    assert_eq!(result.as_deref(), Ok("probe-ok"));
}

#[test]
#[serial_test::serial(env)]
fn unauthorized_origin_zero_connections_ping() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), false);
    let result = ping_completions(&model_config(&other.url()));
    assert_eq!(other.probe.accepts(), 0, "unauthorized origin: {result:?}");
}

#[test]
#[serial_test::serial(env)]
fn unauthorized_origin_zero_connections_check_local_model() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), false);
    let mut config = model_config(&other.url());
    config.embedding_model = "embed-test".to_string();
    let result = crate::embed::client::check_local_model(&config);
    assert_eq!(
        other.probe.accepts(),
        0,
        "unauthorized origin: {:?}",
        result.map(|d| d.dimensions)
    );
}

#[test]
#[serial_test::serial(env)]
fn unauthorized_origin_zero_connections_optional_embed() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), false);
    let down = crate::embed::client::optional_embed_tcp_down(&model_config(&other.url()));
    assert_eq!(other.probe.accepts(), 0, "unauthorized origin probed");
    assert!(down, "an unauthorized origin must count as down");
}

#[test]
#[serial_test::serial(env)]
fn unauthorized_origin_zero_connections_embed_batch() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), false);
    let result = crate::embed::client::embed_batch(&other.url(), "embed-test", &["x"], 5);
    assert_eq!(other.probe.accepts(), 0, "unauthorized origin: {result:?}");
    assert!(result.is_err(), "an unauthorized origin must be an error");
}

#[test]
#[serial_test::serial(env)]
fn authorized_origin_reaches_listener_embed_batch() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), true);
    let result = crate::embed::client::embed_batch(&other.url(), "embed-test", &["x"], 5);
    assert!(other.probe.accepts() >= 1, "allowlisted origin: {result:?}");
    assert!(result.is_ok(), "allowlisted origin: {result:?}");
}

#[test]
#[serial_test::serial(env)]
fn unauthorized_origin_zero_connections_rerank() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), false);
    let result = crate::retrieval::rerank::rerank(&other.url(), "rr", "q", rerank_chunks(), 5);
    assert_eq!(other.probe.accepts(), 0, "unauthorized origin reranked");
    assert_eq!(result[0].entity_id, "a::0", "chunks must stay unranked");
}

#[test]
#[serial_test::serial(env)]
fn authorized_origin_reaches_listener_rerank() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), true);
    let result = crate::retrieval::rerank::rerank(&other.url(), "rr", "q", rerank_chunks(), 5);
    assert!(
        other.probe.accepts() >= 1,
        "allowlisted origin not reranked"
    );
    assert_eq!(result[0].entity_id, "b::0", "rerank reply must reorder");
}

#[test]
#[serial_test::serial(env)]
fn unauthorized_origin_zero_connections_health() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(
        ConnProbe::serve(r#"{"status":"ok","model_loaded":true}"#),
        false,
    );
    let result = probe_generation_health(&model_config(&other.url()));
    assert_eq!(other.probe.accepts(), 0, "unauthorized origin: {result:?}");
}

#[test]
#[serial_test::serial(env)]
fn authorized_origin_reaches_listener_health() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(
        ConnProbe::serve(r#"{"status":"ok","model_loaded":true}"#),
        true,
    );
    let result = probe_generation_health(&model_config(&other.url()));
    assert!(other.probe.accepts() >= 1, "allowlisted origin: {result:?}");
    assert!(
        matches!(result, HealthProbeResult::Ready { .. }),
        "expected Ready, got {result:?}"
    );
}

/// DoD-21 (CONTROL): `localhost` is loopback and reaches an IPv4 listener.
#[test]
#[serial_test::serial(env)]
fn localhost_url_authorized_and_reaches_ipv4_listener() {
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    let local = ConnProbe::serve_model();
    let result = run_complete(&model_config(&format!("http://localhost:{}", local.port())));
    assert!(local.accepts() >= 1, "localhost not reached: {result:?}");
    assert_eq!(result.as_deref(), Ok("probe-ok"));
}

// ---------------------------------------------------------------------------
// Redirects (DoD-22, P6)
// ---------------------------------------------------------------------------

fn redirect_to(location: &str) -> ConnProbe {
    ConnProbe::serve_raw(&format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ))
}

/// Which model POST a redirect test drives.
#[derive(Clone, Copy, Debug)]
enum PostSite {
    Local,
    OpenRouter,
    OllamaCloud,
    Gemini,
    Embed,
    Rerank,
    GeminiWrapper,
}

/// Drive one model POST at `first` (a redirecting listener). Returns a short
/// debug string of the outcome.
fn drive_post(site: PostSite, first: &ConnProbe) -> String {
    let sink = ConnProbe::serve_model();
    match site {
        PostSite::Local => {
            let _origins = loopback_builtins(&sink);
            format!("{:?}", run_complete(&model_config(&first.url())))
        }
        PostSite::OpenRouter => {
            let _origins = TestProviderOrigins::new()
                .gemini(&format!("{}/v1beta/models", sink.url()))
                .openrouter(&format!("{}/api/v1", first.url()));
            let _key = TempEnv::set("OPENROUTER_API_KEY", DUMMY_OPENROUTER_KEY);
            format!("{:?}", run_complete(&model_config("")))
        }
        PostSite::OllamaCloud => {
            let _origins = loopback_builtins(&sink).ollama_cloud_builtin(&first.url());
            let mut config = model_config("");
            config.ollama_cloud_url = Some(first.url());
            config.ollama_cloud_api_key = Some(DUMMY_OLLAMA_KEY.to_string());
            config.ollama_cloud_model = Some("model:cloud".to_string());
            format!("{:?}", run_complete(&config))
        }
        PostSite::Gemini => {
            let _origins = TestProviderOrigins::new()
                .gemini(&format!("{}/v1beta/models", first.url()))
                .openrouter(&format!("{}/api/v1", sink.url()));
            let config = GeminiConfig {
                api_key: Some(DUMMY_GEMINI_KEY.to_string()),
                timeout_secs: Some(5),
                ..GeminiConfig::default()
            };
            format!(
                "{:?}",
                gemini_complete(&config, &test_messages(), &CompletionOptions::default())
            )
        }
        PostSite::Embed => {
            let _origins = loopback_builtins(&sink);
            format!(
                "{:?}",
                crate::embed::client::embed_batch(&first.url(), "embed-test", &["x"], 5)
            )
        }
        PostSite::Rerank => {
            let _origins = loopback_builtins(&sink);
            // rerank degrades to the input order; its refusal is a log line.
            let (out, logs) = crate::test_support::log_capture::capture_thread(|| {
                crate::retrieval::rerank::rerank(&first.url(), "rr", "q", rerank_chunks(), 5)
            });
            format!(
                "{:?} {logs}",
                out.iter().map(|c| &c.entity_id).collect::<Vec<_>>()
            )
        }
        PostSite::GeminiWrapper => {
            let _origins = TestProviderOrigins::new()
                .gemini(&format!("{}/v1beta/models", first.url()))
                .openrouter(&format!("{}/api/v1", sink.url()));
            format!(
                "{:?}",
                crate::gemini::wrapper::run_query(
                    "s",
                    "u",
                    Some(5),
                    "gemini-test",
                    Some(DUMMY_GEMINI_KEY)
                )
            )
        }
    }
}

/// Same-origin 302 on a model POST: no second request to the same listener.
fn assert_post_same_origin_redirect_refused(site: PostSite) {
    let _iso = isolate_cloud_env();
    // The listener answers every request with a redirect to itself.
    let first = redirect_to("/redirected");
    let outcome = drive_post(site, &first);
    let requests = first.requests();
    assert_eq!(
        requests.len(),
        1,
        "{site:?}: same-origin POST redirect followed ({outcome}); heads: {requests:?}"
    );
    assert!(
        outcome.contains("redirect refused"),
        "{site:?}: expected 'redirect refused', got {outcome}"
    );
}

/// Cross-origin 302 on a model POST: the target is never contacted.
fn assert_post_cross_origin_redirect_refused(site: PostSite) {
    let _iso = isolate_cloud_env();
    let target = ConnProbe::serve_model();
    let first = redirect_to(&format!("{}/elsewhere", target.url()));
    let outcome = drive_post(site, &first);
    assert_eq!(
        first.requests().len(),
        1,
        "{site:?}: first hop not reached once ({outcome})"
    );
    assert_eq!(
        target.accepts(),
        0,
        "{site:?}: cross-origin redirect target contacted ({outcome})"
    );
    assert!(
        outcome.contains("redirect refused"),
        "{site:?}: expected 'redirect refused', got {outcome}"
    );
}

macro_rules! post_redirect_tests {
    ($($site:ident => $same:ident, $cross:ident;)*) => {
        $(
            #[test]
            #[serial_test::serial(env)]
            fn $same() {
                assert_post_same_origin_redirect_refused(PostSite::$site);
            }

            #[test]
            #[serial_test::serial(env)]
            fn $cross() {
                assert_post_cross_origin_redirect_refused(PostSite::$site);
            }
        )*
    };
}

post_redirect_tests! {
    Local => post_redirect_refused_local_same_origin, post_redirect_refused_local_cross_origin;
    OpenRouter => post_redirect_refused_openrouter_same_origin, post_redirect_refused_openrouter_cross_origin;
    OllamaCloud => post_redirect_refused_ollama_cloud_same_origin, post_redirect_refused_ollama_cloud_cross_origin;
    Gemini => post_redirect_refused_gemini_same_origin, post_redirect_refused_gemini_cross_origin;
    Embed => post_redirect_refused_embed_same_origin, post_redirect_refused_embed_cross_origin;
    Rerank => post_redirect_refused_rerank_same_origin, post_redirect_refused_rerank_cross_origin;
    GeminiWrapper => post_redirect_refused_gemini_wrapper_same_origin, post_redirect_refused_gemini_wrapper_cross_origin;
}

/// DoD-22 (RED): the generation `/health` GET never follows a cross-origin
/// redirect.
#[test]
#[serial_test::serial(env)]
fn health_cross_origin_redirect_refused() {
    let _iso = isolate_cloud_env();
    let target = ConnProbe::serve(r#"{"status":"ok","model_loaded":true}"#);
    let first = redirect_to(&format!("{}/health", target.url()));
    let result = probe_generation_health(&model_config(&first.url()));
    assert_eq!(first.requests().len(), 1, "first hop: {result:?}");
    assert_eq!(
        target.accepts(),
        0,
        "cross-origin /health redirect followed: {result:?}"
    );
}

/// DoD-22 (CONTROL): a same-origin `/health` redirect is still followed.
#[test]
#[serial_test::serial(env)]
fn health_same_origin_redirect_followed() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    let hop = server.mock(|when, then| {
        when.method(httpmock::Method::GET).path("/health");
        then.status(302).header("Location", "/ready-health");
    });
    let target = server.mock(|when, then| {
        when.method(httpmock::Method::GET).path("/ready-health");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"status":"ok","model_loaded":true}"#);
    });
    let result = probe_generation_health(&model_config(&server.base_url()));
    hop.assert_calls(1);
    target.assert_calls(1);
    assert!(
        matches!(result, HealthProbeResult::Ready { .. }),
        "expected Ready, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Origin table, host classification and structural pins (0614 D1, NEW)
// ---------------------------------------------------------------------------

/// NEW: every row of the D1 origin table, including the reason text, which
/// names the origin only (never a path, query, userinfo or credential).
#[test]
#[serial_test::serial(env)]
fn authorize_truth_table() {
    use crate::config::model::Provider;
    use crate::local_model::egress::{EgressCredential, authorize_origin};
    let _iso = isolate_cloud_env();
    let _origins = TestProviderOrigins::new()
        .gemini("https://gemini.builtin.test/v1beta/models")
        .openrouter("https://openrouter.builtin.test/api/v1")
        .ollama_cloud_builtin("https://ollama.builtin.test");
    let paired = |url: &str| EgressCredential::EndpointKey {
        paired_origin: url::Url::parse(url).expect("url").origin(),
    };
    let none = EgressCredential::None;
    let pk = EgressCredential::ProviderKey;
    let or = Some(Provider::OpenRouter);
    let gem = Some(Provider::Gemini);
    let oc = Some(Provider::OllamaCloud);

    struct Row<'a> {
        name: &'a str,
        url: &'a str,
        provider: Option<Provider>,
        credential: EgressCredential,
        allowed: bool,
        reason: &'a str,
    }
    let rows = vec![
        // Built-in origins: own provider only, whatever the credential.
        Row {
            name: "own builtin + provider key",
            url: "https://openrouter.builtin.test/api/v1/chat/completions",
            provider: or,
            credential: pk.clone(),
            allowed: true,
            reason: "",
        },
        Row {
            name: "gemini builtin + provider key",
            url: "https://gemini.builtin.test/v1beta/models/x:generateContent?key=secretq",
            provider: gem,
            credential: pk.clone(),
            allowed: true,
            reason: "",
        },
        Row {
            name: "ollama builtin + provider key",
            url: "https://ollama.builtin.test/v1/chat/completions",
            provider: oc,
            credential: pk.clone(),
            allowed: true,
            reason: "",
        },
        Row {
            name: "other provider's builtin",
            url: "https://gemini.builtin.test/v1beta",
            provider: or,
            credential: pk.clone(),
            allowed: false,
            reason: "it is the Gemini origin",
        },
        Row {
            name: "builtin for a local request",
            url: "https://openrouter.builtin.test/api/v1",
            provider: None,
            credential: none.clone(),
            allowed: false,
            reason: "it is the OpenRouter origin",
        },
        // Loopback.
        Row {
            name: "loopback, no credential",
            url: "http://127.0.0.1:8081/v1",
            provider: None,
            credential: none.clone(),
            allowed: true,
            reason: "",
        },
        Row {
            name: "loopback localhost, no credential",
            url: "http://localhost:8081",
            provider: None,
            credential: none.clone(),
            allowed: true,
            reason: "",
        },
        Row {
            name: "loopback ::1, no credential",
            url: "http://[::1]:8081",
            provider: None,
            credential: none.clone(),
            allowed: true,
            reason: "",
        },
        Row {
            name: "loopback + provider key (P4)",
            url: "http://127.0.0.1:8081",
            provider: or,
            credential: pk.clone(),
            allowed: false,
            reason: "a provider API key is sent only to the provider's own HTTPS origin",
        },
        Row {
            name: "loopback + paired endpoint key over http",
            url: "http://127.0.0.1:8081/api/v1",
            provider: or,
            credential: paired("http://127.0.0.1:8081"),
            allowed: true,
            reason: "",
        },
        Row {
            name: "loopback + endpoint key paired elsewhere",
            url: "http://127.0.0.1:8081",
            provider: or,
            credential: paired("http://127.0.0.1:9999"),
            allowed: false,
            reason: "paired with a different origin",
        },
        // Other origins.
        Row {
            name: "other + provider key",
            url: "https://gateway.example.test/v1",
            provider: or,
            credential: pk.clone(),
            allowed: false,
            reason: "a provider API key is sent only to the provider's own HTTPS origin",
        },
        Row {
            name: "other + paired endpoint key, https",
            url: "https://gateway.example.test/v1",
            provider: or,
            credential: paired("https://gateway.example.test"),
            allowed: true,
            reason: "",
        },
        Row {
            name: "other + paired endpoint key, default port spelled",
            url: "https://gateway.example.test:443/v1",
            provider: or,
            credential: paired("https://gateway.example.test"),
            allowed: true,
            reason: "",
        },
        Row {
            name: "other + paired endpoint key, http",
            url: "http://gateway.example.test/v1",
            provider: or,
            credential: paired("http://gateway.example.test"),
            allowed: false,
            reason: "only over https",
        },
        Row {
            name: "other + endpoint key, port differs",
            url: "https://gateway.example.test:8443/v1",
            provider: or,
            credential: paired("https://gateway.example.test"),
            allowed: false,
            reason: "paired with a different origin",
        },
        Row {
            name: "other + endpoint key, scheme differs",
            url: "http://gateway.example.test:443/v1",
            provider: or,
            credential: paired("https://gateway.example.test"),
            allowed: false,
            reason: "paired with a different origin",
        },
        Row {
            name: "other, no credential, not host-named",
            url: "http://remote.example.test:8081/v1",
            provider: None,
            credential: none.clone(),
            allowed: false,
            reason: "LEDGERFUL_MODEL_ALLOWED_ORIGINS",
        },
        Row {
            name: "unparsable",
            url: "not a url",
            provider: None,
            credential: none.clone(),
            allowed: false,
            reason: "the URL does not parse",
        },
        Row {
            name: "non-http scheme",
            url: "file:///etc/passwd",
            provider: None,
            credential: none.clone(),
            allowed: false,
            reason: "only http and https",
        },
    ];
    for row in &rows {
        let result = authorize_origin(row.url, row.provider, &row.credential);
        assert_eq!(result.is_ok(), row.allowed, "{}: {result:?}", row.name);
        if let Err(text) = result {
            assert!(
                text.starts_with("cloud_policy_forbidden: model endpoint "),
                "{}: {text}",
                row.name
            );
            assert!(text.contains(row.reason), "{}: {text}", row.name);
            for leak in ["/v1", "/api", "secretq", "?key", "passwd"] {
                assert!(
                    !text.contains(leak),
                    "{}: refusal names more than the origin: {text}",
                    row.name
                );
            }
        }
    }

    // Host-named origins (process environment only) allow a credential-free
    // request to another origin; the allowlist and each URL variable count.
    let remote = "http://remote.example.test:8081/v1";
    {
        let _allow = TempEnv::set(
            "LEDGERFUL_MODEL_ALLOWED_ORIGINS",
            " https://x.example.test , http://remote.example.test:8081 ",
        );
        assert_eq!(authorize_origin(remote, None, &none), Ok(()));
        // The allowlist never authorizes a credential.
        assert!(authorize_origin(remote, or, &pk).is_err());
    }
    for var in crate::config::model::credentials::PROCESS_URL_VARS {
        let _named = TempEnv::set(var, "http://remote.example.test:8081/whatever");
        assert_eq!(authorize_origin(remote, None, &none), Ok(()), "{var}");
    }
    assert!(authorize_origin(remote, None, &none).is_err());
}

/// NEW: `localhost.` (trailing dot) and look-alike names are not loopback.
#[test]
#[serial_test::serial(env)]
fn localhost_trailing_dot_is_other_origin() {
    use crate::local_model::egress::{EgressCredential, authorize_origin};
    let _iso = isolate_cloud_env();
    for url in [
        "http://localhost.:8081",
        "http://localhost.example.test:8081",
        "http://127.0.0.1.example.test:8081",
    ] {
        let result = authorize_origin(url, None, &EgressCredential::None);
        assert!(result.is_err(), "{url} treated as loopback: {result:?}");
    }
}

/// NEW: an IPv6 loopback literal is authorized and reaches a listener bound
/// to `[::1]` (skipped when the host has no IPv6 loopback).
#[test]
#[serial_test::serial(env)]
fn ipv6_literal_authorized_and_reaches_listener() {
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
        eprintln!("skipped: no IPv6 loopback on this host");
        return;
    };
    let port = listener.local_addr().expect("addr").port();
    let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&accepted);
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming().flatten() {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut stream = stream;
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let body = r#"{"choices":[{"message":{"content":"probe-ok"},"finish_reason":"stop"}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let config = model_config(&format!("http://[::1]:{port}"));
    let result = run_complete(&config);
    assert!(
        accepted.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "IPv6 loopback listener not reached: {result:?}"
    );
    assert_eq!(sink.accepts(), 0, "a provider origin was contacted");
}

/// NEW: `.env` is opened only by `config::model::credentials`; no other
/// source file names a dotenv path or the removed reader.
#[test]
fn dotenv_readers_structurally_pinned() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path.strip_prefix(&root).expect("rel");
            let rel_text = rel.to_string_lossy().replace('\\', "/");
            if rel_text == "config/model/credentials.rs"
                || rel_text == "local_model/client/origin_tests.rs"
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("read");
            for needle in [
                "Path::new(\".env\")",
                "join(\".env\")",
                "read_env_key",
                "dotenvy",
                "dotenv::",
            ] {
                if text.contains(needle) {
                    offenders.push(format!("{rel_text}: {needle}"));
                }
            }
        }
    }
    // Not readers: the env-schema indexer parses `.env.example` templates as
    // declarations only, and the redactor classifies `.env` as a secret path.
    offenders.retain(|o| {
        !o.starts_with("index/env_schema") && o != "impact/redact.rs: Path::new(\".env\")"
    });
    assert!(
        offenders.is_empty(),
        "dotenv readers outside credentials.rs: {offenders:#?}"
    );
}

/// R3 (Codex round 2 #6): each surface is asserted on its own, with a
/// dotenv-only Gemini key (positive, root and nested) and a no-key control
/// (negative): runtime arm, `ask` selection, `doctor` readiness, and
/// `config verify` (rendered report). No combined tuple.
#[test]
#[serial_test::serial(env)]
fn resolver_agrees_across_runtime_ask_doctor_config_verify() {
    use crate::config::model::Provider;
    use crate::local_model::client::cloud::{CloudArm, resolve_cloud_arm};
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    // A loopback local model is configured, so `ask` / `doctor` pick Gemini
    // only when they see a Gemini key (nothing here opens a connection).
    let mut config = crate::config::model::Config::default();
    config.local_model.base_url = "http://127.0.0.1:8081".to_string();
    config.local_model.generation_url = None;
    config.gemini.api_key = None;

    let assert_surfaces = |label: &str, expect_key: bool| {
        let runtime = resolve_cloud_arm(Provider::Gemini, &config.local_model);
        assert_eq!(
            matches!(runtime, CloudArm::Ready(_)),
            expect_key,
            "{label}: runtime arm {runtime:?}"
        );
        let ask = format!("{:?}", crate::commands::ask::resolve_backend(&config, None));
        assert_eq!(
            ask,
            if expect_key { "Gemini" } else { "Local" },
            "{label}: ask"
        );
        let doctor = crate::commands::doctor::format_active_ask_backend(&config);
        if expect_key {
            assert_eq!(doctor, "Gemini (Cloud)", "{label}: doctor");
        } else {
            assert!(doctor.starts_with("Local"), "{label}: doctor {doctor}");
        }
        let verify = crate::commands::config_verify::render_verify_report(
            &config,
            true,
            Some("backend"),
            false,
        )
        .expect("config verify");
        if expect_key {
            assert!(
                verify.contains("\"Gemini\"") && verify.contains("API key present"),
                "{label}: config verify {verify}"
            );
        } else {
            assert!(
                verify.contains("\"Local\"") && !verify.contains("API key present"),
                "{label}: config verify {verify}"
            );
        }
        assert_eq!(
            crate::config::model::credentials::gemini_api_key(None).is_some(),
            expect_key,
            "{label}: Gemini wrapper/client key"
        );
    };

    // Negative control: no repository .env.
    let plain = tempfile::tempdir().expect("tempdir");
    git(plain.path(), &["init", "--quiet"]);
    {
        let _cwd = CwdGuard::enter(plain.path());
        assert_surfaces("control", false);
    }

    // Positive: the key exists only in the repository-root .env.
    let (_tmp, root) = repo_with_root_dotenv(&format!("GEMINI_API_KEY={DUMMY_GEMINI_KEY}\n"));
    let nested = root.join("a").join("b");
    std::fs::create_dir_all(&nested).expect("nested");
    {
        let _cwd = CwdGuard::enter(&root);
        assert_surfaces("root", true);
    }
    {
        let _cwd = CwdGuard::enter(&nested);
        assert_surfaces("nested", true);
    }
    assert_eq!(sink.accepts(), 0, "resolution must not contact anything");
}

// ---------------------------------------------------------------------------
// Host-controlled user/global config (0614 D1 coordinator decision)
// ---------------------------------------------------------------------------

/// Clears the process-global host-config origin registry on entry and exit.
struct HostConfigOrigins;

impl HostConfigOrigins {
    fn reset() -> Self {
        crate::local_model::egress::clear_host_config_origins();
        Self
    }
}

impl Drop for HostConfigOrigins {
    fn drop(&mut self) {
        crate::local_model::egress::clear_host_config_origins();
    }
}

fn local_model_toml(url: &str) -> String {
    format!(
        "[local_model]\nbase_url = \"{url}\"\ngeneration_model = \"test-model\"\ntimeout_secs = 5\n"
    )
}

/// A temp home whose `.ledgerful/default-config.toml` holds `contents`, made
/// the user config through USERPROFILE / HOME (override removed).
fn user_home_with(contents: Option<&str>) -> (tempfile::TempDir, Vec<TempEnv>) {
    let home = tempfile::tempdir().expect("home");
    if let Some(contents) = contents {
        std::fs::create_dir_all(home.path().join(".ledgerful")).expect("mkdir");
        std::fs::write(
            home.path().join(".ledgerful").join("default-config.toml"),
            contents,
        )
        .expect("write user config");
    }
    let home_str = home.path().to_string_lossy().to_string();
    let guards = vec![
        TempEnv::set("USERPROFILE", &home_str),
        TempEnv::set("HOME", &home_str),
        TempEnv::remove("LEDGERFUL_DEFAULT_CONFIG"),
    ];
    (home, guards)
}

/// Temp git work tree (no `.ledgerful/config.toml` unless `repo_config`).
fn repo_layout(repo_config: Option<&str>) -> (tempfile::TempDir, crate::state::layout::Layout) {
    let tmp = tempfile::tempdir().expect("repo");
    let root = tmp.path().canonicalize().expect("canonical");
    git(&root, &["init", "--quiet"]);
    let root = camino::Utf8PathBuf::from_path_buf(root).expect("utf8 root");
    let layout = crate::state::layout::Layout::new(&root);
    if let Some(contents) = repo_config {
        std::fs::create_dir_all(layout.state_dir.as_std_path()).expect("state dir");
        std::fs::write(layout.config_file().as_std_path(), contents).expect("repo config");
    }
    (tmp, layout)
}

/// NEW (CONTROL): a remote model URL in the user/global config (outside the
/// repository; host-controlled) is authorized and reached.
#[test]
#[serial_test::serial(env)]
fn host_config_remote_url_reaches_listener() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(Some(&local_model_toml(&url)));
    let (_repo, layout) = repo_layout(None);
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "user config not loaded");
    let result = run_complete(&config.local_model);
    assert!(
        remote.accepts() >= 1,
        "user-config remote URL not reached: {result:?}"
    );
    assert_eq!(sink.accepts(), 0);
}

/// NEW (RED-style): the same remote URL in the repository config is refused
/// before any connection.
#[test]
#[serial_test::serial(env)]
fn repo_config_remote_url_refused_zero_connections() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_repo, layout) = repo_layout(Some(&local_model_toml(&url)));
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "repo config not loaded");
    let result = run_complete(&config.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "repository-config remote URL was contacted: {result:?}"
    );
    let err = result.expect_err("refused");
    assert!(err.contains("cloud_policy_forbidden"), "{err}");
    assert_eq!(sink.accepts(), 0);
}

/// NEW (RED-style): a default-config file that lives inside the work tree
/// (selected through LEDGERFUL_DEFAULT_CONFIG) is repository config.
#[test]
#[serial_test::serial(env)]
fn default_config_inside_worktree_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_repo, layout) = repo_layout(None);
    let inside = layout.root.join("shipped-default.toml");
    std::fs::write(inside.as_std_path(), local_model_toml(&url)).expect("write");
    let _override = TempEnv::set("LEDGERFUL_DEFAULT_CONFIG", inside.as_str());
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "template not loaded");
    let result = run_complete(&config.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "an in-repository default config was treated as host-controlled: {result:?}"
    );
}

/// NEW: a host-controlled config URL still gets no provider key — the Ollama
/// Cloud key goes only to the Ollama built-in origin.
#[test]
#[serial_test::serial(env)]
fn host_config_url_never_receives_provider_key() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let toml = format!(
        "[local_model]\nbase_url = \"\"\ngeneration_model = \"test-model\"\ntimeout_secs = 5\nollama_cloud_url = \"{url}\"\nollama_cloud_model = \"model:cloud\"\n"
    );
    let (_home, _env) = user_home_with(Some(&toml));
    let _key = TempEnv::set("OLLAMA_CLOUD_API_KEY", DUMMY_OLLAMA_KEY);
    let (_repo, layout) = repo_layout(None);
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(
        config.local_model.ollama_cloud_url.as_deref(),
        Some(url.as_str())
    );
    let result = run_complete(&config.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "provider key sent to a host-config custom origin: {result:?}"
    );
    assert!(
        !has_header(&sink.requests(), "authorization", &bearer(DUMMY_OLLAMA_KEY)),
        "key leaked to another origin"
    );
}

// ---------------------------------------------------------------------------
// Codex round 1 regressions (0614 PR-3 round 2)
// ---------------------------------------------------------------------------

/// R2-P1 (RED): a dedicated Ollama gateway key paired with the process-env
/// gateway URL is never sent to an Ollama built-in origin chosen by config.
/// With no provider key the built-in destination carries no credential, so
/// the arm is unconfigured and nothing is contacted.
#[test]
#[serial_test::serial(env)]
fn dedicated_key_never_sent_to_builtin_origin() {
    use crate::config::model::Provider;
    use crate::local_model::client::cloud::{CloudArm, resolve_cloud_arm};
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let builtin = ConnProbe::serve_model();
    let gateway = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).ollama_cloud_builtin(&builtin.url());
    let _url = TempEnv::set("OLLAMA_CLOUD_URL", &gateway.url());
    let _key = TempEnv::set(
        "LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY",
        DUMMY_OLLAMA_ENDPOINT_KEY,
    );
    let mut config = model_config("");
    config.ollama_cloud_url = Some(builtin.url());
    config.ollama_cloud_model = Some("model:cloud".to_string());

    let arm = resolve_cloud_arm(Provider::OllamaCloud, &config);
    let result = run_complete(&config);
    assert!(
        !has_header(
            &builtin.requests(),
            "authorization",
            &bearer(DUMMY_OLLAMA_ENDPOINT_KEY)
        ),
        "dedicated gateway key sent to the built-in origin: {result:?}"
    );
    assert_eq!(
        builtin.accepts(),
        0,
        "built-in origin contacted without a provider key: {result:?}"
    );
    assert_eq!(
        gateway.accepts(),
        0,
        "config URL wins; the gateway is not the destination"
    );
    assert_eq!(
        arm,
        CloudArm::Absent,
        "arm must be unconfigured, got {arm:?}"
    );
}

/// R2-P1 (RED): the gate itself refuses a dedicated endpoint key on any
/// origin other than its paired one, built-in origins included.
#[test]
#[serial_test::serial(env)]
fn dedicated_key_refused_on_builtin_origin_by_gate() {
    use crate::config::model::Provider;
    use crate::local_model::egress::{EgressCredential, authorize_origin};
    let _iso = isolate_cloud_env();
    let _origins = TestProviderOrigins::new()
        .gemini("https://gemini.builtin.test/v1beta/models")
        .openrouter("https://openrouter.builtin.test/api/v1")
        .ollama_cloud_builtin("https://ollama.builtin.test");
    let paired = EgressCredential::EndpointKey {
        paired_origin: url::Url::parse("https://gateway.example.test")
            .expect("url")
            .origin(),
    };
    for (url, provider) in [
        (
            "https://ollama.builtin.test/api/chat",
            Provider::OllamaCloud,
        ),
        (
            "https://openrouter.builtin.test/api/v1/chat/completions",
            Provider::OpenRouter,
        ),
    ] {
        let result = authorize_origin(url, Some(provider), &paired);
        assert!(
            result.is_err(),
            "{url}: dedicated key allowed on a built-in origin"
        );
    }
}

/// R2-P2 (RED): a URL with user information is refused outright with a fixed
/// error; neither the authority host nor a host named in the userinfo is
/// contacted.
#[test]
#[serial_test::serial(env)]
fn userinfo_url_refused_zero_connections() {
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let authority = ConnProbe::serve_model();
    let decoy = ConnProbe::serve_model();
    let url = format!(
        "http://model.test:{}@127.0.0.1:{}",
        decoy.port(),
        authority.port()
    );
    let result = run_complete(&model_config(&url));
    assert_eq!(
        authority.accepts(),
        0,
        "userinfo URL reached its host: {result:?}"
    );
    assert_eq!(decoy.accepts(), 0, "userinfo host contacted: {result:?}");
    let err = result.expect_err("refused");
    assert!(
        err.contains("user information"),
        "fixed userinfo error expected: {err}"
    );
    assert!(
        !err.contains("model.test"),
        "refusal echoed the userinfo: {err}"
    );
}

/// R2-P2 (RED): the TCP probe uses the authorized host and effective port of
/// the URL the gate parsed; a query after an explicit port does not move the
/// probe to another port.
#[test]
#[serial_test::serial(env)]
fn probe_uses_authorized_port_with_query() {
    let _iso = isolate_cloud_env();
    let listener = ConnProbe::serve_model();
    let url = format!("http://127.0.0.1:{}?mode=x", listener.port());
    let target = crate::local_model::egress::authorize(
        &crate::local_model::egress::ModelTarget::model(&url, "Local model server"),
    )
    .expect("loopback authorized");
    let reachable = target.probe(std::time::Duration::from_secs(2));
    assert!(reachable, "probe did not reach the authorized port");
    assert_eq!(listener.accepts(), 1, "probe went to another destination");
}

/// R2-P2 (RED): a default-config path selected inside the work tree is
/// repository config even when a link at that path leads outside.
#[test]
#[serial_test::serial(env)]
fn host_config_link_inside_repo_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(outside.path().join("cfg.toml"), local_model_toml(&url)).expect("write");
    let (_repo, layout) = repo_layout(None);
    let link_dir = layout.root.as_std_path().join("linked");
    if !make_dir_link(&link_dir, outside.path()) {
        eprintln!(
            "SKIP host_config_link_inside_repo_is_repo_config: cannot create a directory link"
        );
        return;
    }
    let selected = link_dir.join("cfg.toml");
    let _override = TempEnv::set("LEDGERFUL_DEFAULT_CONFIG", &selected.to_string_lossy());
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(
        config.local_model.base_url, url,
        "linked template not loaded"
    );
    let result = run_complete(&config.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "a template selected inside the repository gained host authorization: {result:?}"
    );
}

/// Directory link (Windows junction, Unix symlink). `false` when unsupported.
fn make_dir_link(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (link, target);
        false
    }
}

/// R2-P2 (RED): host-named config origins are scoped to the current load; a
/// reload whose user config no longer names an origin de-authorizes it.
#[test]
#[serial_test::serial(env)]
fn host_config_reload_deauthorizes_origin() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (home, _env) = user_home_with(Some(&local_model_toml(&url)));
    let (_repo, layout) = repo_layout(None);
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    let first = crate::config::load::load_config(&layout).expect("first load");
    std::fs::write(
        home.path().join(".ledgerful").join("default-config.toml"),
        local_model_toml("http://127.0.0.1:9"),
    )
    .expect("rewrite user config");
    let _second = crate::config::load::load_config(&layout).expect("reload");
    let result = run_complete(&first.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "an origin removed from the user config stayed authorized: {result:?}"
    );
}

/// R2-P2 (RED): configured Gemini key that is blank, and an empty
/// `GEMINI_API_KEY`, are absent everywhere: ask selection, doctor readiness,
/// `config verify` and the runtime clients agree.
#[test]
#[serial_test::serial(env)]
fn blank_credentials_agree_across_entry_points() {
    use crate::config::model::Provider;
    use crate::local_model::client::cloud::{CloudArm, resolve_cloud_arm};
    let _iso = isolate_cloud_env();
    let gemini = ConnProbe::serve_model();
    let _origins = TestProviderOrigins::new()
        .gemini(&format!("{}/v1beta/models", gemini.url()))
        .openrouter(&format!("{}/api/v1", gemini.url()));
    let plain = tempfile::tempdir().expect("tempdir");
    git(plain.path(), &["init", "--quiet"]);
    let _cwd = CwdGuard::enter(plain.path());

    // Case A: empty env key + a valid local backend → Local everywhere.
    {
        let _empty = TempEnv::set("GEMINI_API_KEY", "");
        let mut config = crate::config::model::Config::default();
        config.local_model.base_url = "http://127.0.0.1:8081".to_string();
        config.gemini.api_key = None;
        let ask = format!("{:?}", crate::commands::ask::resolve_backend(&config, None));
        let doctor = crate::commands::doctor::format_active_ask_backend(&config);
        let verify = crate::commands::config_verify::render_verify_report(
            &config,
            true,
            Some("backend"),
            false,
        )
        .expect("verify");
        let runtime = resolve_cloud_arm(Provider::Gemini, &config.local_model);
        assert_eq!(ask, "Local", "ask selected Gemini on an empty key");
        assert!(doctor.starts_with("Local"), "doctor: {doctor}");
        assert!(verify.contains("\"Local\""), "config verify: {verify}");
        assert_eq!(runtime, CloudArm::Absent);
    }

    // Case B: whitespace configured key + valid env key → the env key is used.
    {
        let _env_key = TempEnv::set("GEMINI_API_KEY", DUMMY_GEMINI_KEY);
        let mut config = crate::config::model::Config::default();
        config.local_model.base_url = "http://127.0.0.1:8081".to_string();
        config.gemini.api_key = Some("   ".to_string());
        config.gemini.timeout_secs = Some(5);
        let ask = format!("{:?}", crate::commands::ask::resolve_backend(&config, None));
        let doctor = crate::commands::doctor::format_active_ask_backend(&config);
        let verify = crate::commands::config_verify::render_verify_report(
            &config,
            true,
            Some("backend"),
            false,
        )
        .expect("verify");
        assert_eq!(ask, "Gemini");
        assert_eq!(doctor, "Gemini (Cloud)");
        assert!(
            verify.contains("API key present"),
            "config verify: {verify}"
        );
        let result = gemini_complete(
            &config.gemini,
            &test_messages(),
            &CompletionOptions::default(),
        );
        assert!(
            has_header(&gemini.requests(), "x-goog-api-key", DUMMY_GEMINI_KEY),
            "runtime Gemini client did not fall back to the env key: {result:?}"
        );
    }
}

/// R2-P2 (RED): with `--verbose`-equivalent logging (debug filter plus the
/// `log` bridge the CLI installs), no Gemini request writes its key to logs.
#[test]
#[serial_test::serial(env)]
fn gemini_transport_never_logs_api_key() {
    if !crate::test_support::log_capture::install_global() {
        eprintln!("SKIP gemini_transport_never_logs_api_key: a global subscriber exists");
        return;
    }
    let _iso = isolate_cloud_env();
    let gemini = ConnProbe::serve_model();
    let _origins = TestProviderOrigins::new()
        .gemini(&format!("{}/v1beta/models", gemini.url()))
        .openrouter(&format!("{}/api/v1", gemini.url()));
    const MARKER: &str = "gemini-marker-key-not-real";
    let _ = crate::test_support::log_capture::take_global();
    let config = GeminiConfig {
        api_key: Some(MARKER.to_string()),
        timeout_secs: Some(5),
        ..GeminiConfig::default()
    };
    let completion = gemini_complete(&config, &test_messages(), &CompletionOptions::default());
    let wrapper = crate::gemini::wrapper::run_query("s", "u", Some(5), "gemini-test", Some(MARKER));
    tracing::debug!("log-capture-sanity");
    let logs = crate::test_support::log_capture::take_global();
    assert!(logs.contains("log-capture-sanity"), "capture not installed");
    assert!(
        gemini.accepts() >= 2,
        "both clients must send: {completion:?} {wrapper:?}"
    );
    assert!(
        !logs.contains(MARKER),
        "Gemini key appeared in logs:\n{logs}"
    );
}

/// R2-P2 (RED): model probe and transport logs name the origin only, never
/// the path or query of a model URL.
#[test]
#[serial_test::serial(env)]
fn model_logs_print_origin_only() {
    if !crate::test_support::log_capture::install_global() {
        eprintln!("SKIP model_logs_print_origin_only: a global subscriber exists");
        return;
    }
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    let local = ConnProbe::serve_model();
    let _ = crate::test_support::log_capture::take_global();
    let base = format!("{}/pathmarker", local.url());
    let result = run_complete(&model_config(&base));
    let mut embed = model_config(&base);
    embed.embedding_model = "embed-test".to_string();
    let _ = crate::embed::client::check_local_model(&embed);
    tracing::debug!("log-capture-sanity");
    let logs = crate::test_support::log_capture::take_global();
    assert!(logs.contains("log-capture-sanity"), "capture not installed");
    assert!(local.accepts() >= 1, "listener not reached: {result:?}");
    assert!(
        !logs.contains("pathmarker"),
        "a model URL path appeared in logs:\n{logs}"
    );
}

/// R2-P2 (advisor follow-up): failure paths (connection dropped after the
/// probe, HTTP 500, dead port) log and return the origin only for complete,
/// embed and rerank: ureq's transport `Display` starts with the full URL.
#[test]
#[serial_test::serial(env)]
fn model_failure_logs_print_origin_only() {
    if !crate::test_support::log_capture::install_global() {
        eprintln!("SKIP model_failure_logs_print_origin_only: a global subscriber exists");
        return;
    }
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    let dropped = ConnProbe::serve_raw("");
    let failing = ConnProbe::serve_raw(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom",
    );
    let dead_port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("free port");
    let dead = format!("http://127.0.0.1:{dead_port}");
    let _ = crate::test_support::log_capture::take_global();
    let mut outcomes = Vec::new();
    for origin in [dropped.url(), failing.url(), dead] {
        let base = format!("{origin}/pathmarker?q=querymarker");
        outcomes.push(format!("{:?}", run_complete(&model_config(&base))));
        outcomes.push(format!(
            "{:?}",
            crate::embed::client::embed_batch(&base, "embed-test", &["x"], 3)
        ));
        let _ = crate::retrieval::rerank::rerank(&base, "rr", "q", rerank_chunks(), 3);
    }
    tracing::debug!("log-capture-sanity");
    let logs = crate::test_support::log_capture::take_global();
    assert!(logs.contains("log-capture-sanity"), "capture not installed");
    assert!(
        dropped.accepts() >= 1 && failing.accepts() >= 1,
        "{outcomes:?}"
    );
    for marker in ["pathmarker", "querymarker"] {
        assert!(!logs.contains(marker), "{marker} appeared in logs:\n{logs}");
        for outcome in &outcomes {
            assert!(
                !outcome.contains(marker),
                "{marker} in returned error: {outcome}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Codex round 2 regressions (0614 PR-3 round 3)
// ---------------------------------------------------------------------------

/// R3 (RED): template provenance starts from the physically discovered
/// checkout of the invocation directory. When repository config moves the
/// work tree elsewhere (`core.worktree`), a template inside the invocation
/// checkout is still repository config.
#[test]
#[serial_test::serial(env)]
fn template_in_invocation_checkout_with_configured_worktree_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let checkout_tmp = tempfile::tempdir().expect("checkout");
    let checkout = checkout_tmp.path().canonicalize().expect("canonical");
    git(&checkout, &["init", "--quiet"]);
    let elsewhere_tmp = tempfile::tempdir().expect("elsewhere");
    let elsewhere = elsewhere_tmp.path().canonicalize().expect("canonical");
    git(
        &checkout,
        &["config", "core.worktree", &elsewhere.to_string_lossy()],
    );
    let template = checkout.join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let _override = TempEnv::set("LEDGERFUL_DEFAULT_CONFIG", &template.to_string_lossy());
    let _cwd = CwdGuard::enter(&checkout);
    let root = camino::Utf8PathBuf::from_path_buf(elsewhere.clone()).expect("utf8");
    let layout = crate::state::layout::Layout::new(&root);

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "template not loaded");
    let result = run_complete(&config.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "a template in the invocation checkout gained host authorization: {result:?}"
    );
}

/// R3 (RED): in a linked worktree, a template in the main checkout (outside
/// the shared state directory) is repository config.
#[test]
#[serial_test::serial(env)]
fn template_in_main_checkout_of_linked_worktree_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let main_tmp = tempfile::tempdir().expect("main");
    let main = main_tmp.path().canonicalize().expect("canonical");
    git(&main, &["init", "--quiet"]);
    std::fs::write(main.join("README"), "x").expect("write");
    git(&main, &["add", "README"]);
    git(&main, &["commit", "--quiet", "-m", "fixture"]);
    let holder = tempfile::tempdir().expect("holder");
    // git rejects `\\?\` verbatim paths: add with the plain path.
    let plain = holder.path().join("linked");
    git(
        &main,
        &["worktree", "add", "--quiet", &plain.to_string_lossy()],
    );
    let linked = plain.canonicalize().expect("canonical");
    let template = main.join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let _override = TempEnv::set("LEDGERFUL_DEFAULT_CONFIG", &template.to_string_lossy());
    let _cwd = CwdGuard::enter(&linked);
    let layout = crate::state::layout::Layout::from_roots(
        camino::Utf8PathBuf::from_path_buf(linked.clone()).expect("utf8"),
        camino::Utf8PathBuf::from_path_buf(main.join(".ledgerful")).expect("utf8"),
    );

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "template not loaded");
    let result = run_complete(&config.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "a template in the main checkout gained host authorization: {result:?}"
    );
}

/// R3 (RED): a reload whose host config parses but fails validation returns
/// an error and authorizes none of its origins (fail closed: host-config
/// origins are cleared; process-env origins are unaffected).
#[test]
#[serial_test::serial(env)]
fn host_config_failed_validation_authorizes_nothing() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (home, _env) = user_home_with(Some(&local_model_toml(&url)));
    let (_repo, layout) = repo_layout(None);
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    let first = crate::config::load::load_config(&layout).expect("first load");
    std::fs::write(
        home.path().join(".ledgerful").join("default-config.toml"),
        format!("{}[gemini]\ntimeout_secs = 0\n", local_model_toml(&url)),
    )
    .expect("rewrite user config");
    let reload = crate::config::load::load_config(&layout);
    assert!(reload.is_err(), "invalid setting must fail validation");
    let result = run_complete(&first.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "a config that failed validation left its origins authorized: {result:?}"
    );
}

/// 0747: a refused local origin stops the request; the approved cloud arm
/// runs only when a person chose it. The refused listener sees no connection.
#[test]
#[serial_test::serial(env)]
fn refused_local_origin_reaches_cloud_only_by_choice() {
    let _iso = isolate_cloud_env();
    let cloud = ConnProbe::serve_model();
    let _origins = loopback_builtins(&cloud).with_test_resolver("model.test");
    let refused = ConnProbe::serve_model();
    let _key = TempEnv::set("OPENROUTER_API_KEY", DUMMY_OPENROUTER_KEY);
    let config = model_config(&format!("http://model.test:{}", refused.port()));
    let stopped = run_complete(&config);
    assert!(stopped.is_err(), "refused local must stop: {stopped:?}");
    assert_eq!(cloud.accepts(), 0, "cloud contacted: {stopped:?}");
    let _explicit = crate::local_model::egress::allow_explicit_cloud(
        crate::config::model::Provider::OpenRouter,
    );
    let result = run_complete(&config);
    assert_eq!(
        refused.accepts(),
        0,
        "refused local origin contacted: {result:?}"
    );
    assert!(cloud.accepts() >= 1, "chosen cloud not tried: {result:?}");
    assert!(result.is_ok(), "chosen cloud must succeed: {result:?}");

    // Still stops under the forbidden cloud policy and under LEDGERFUL_NO_NETWORK.
    let before = cloud.accepts();
    {
        let _policy = TempEnv::set(
            crate::local_model::cloud_policy::CLOUD_POLICY_ENV,
            crate::local_model::cloud_policy::CLOUD_POLICY_FORBIDDEN_VALUE,
        );
        let denied = run_complete(&config);
        assert!(denied.is_err(), "forbidden policy must stop: {denied:?}");
    }
    {
        let _offline = TempEnv::set("LEDGERFUL_NO_NETWORK", "1");
        let denied = run_complete(&config);
        assert!(denied.is_err(), "offline must stop: {denied:?}");
    }
    assert_eq!(cloud.accepts(), before, "cloud contacted under a stop");
    assert_eq!(refused.accepts(), 0);
}

/// R3 (RED): a malformed credential header never echoes the credential:
/// ureq's `BadHeader` text (which includes the header value) is replaced by a
/// fixed message, for the Gemini client and the Gemini wrapper.
#[test]
#[serial_test::serial(env)]
fn malformed_credential_header_never_echoed() {
    let _iso = isolate_cloud_env();
    let gemini = ConnProbe::serve_model();
    let _origins = TestProviderOrigins::new()
        .gemini(&format!("{}/v1beta/models", gemini.url()))
        .openrouter(&format!("{}/api/v1", gemini.url()));
    const BAD: &str = "badheadermarker\nsecond-line";
    let config = GeminiConfig {
        api_key: Some(BAD.to_string()),
        timeout_secs: Some(5),
        ..GeminiConfig::default()
    };
    let client = gemini_complete(&config, &test_messages(), &CompletionOptions::default());
    let wrapper = crate::gemini::wrapper::run_query("s", "u", Some(5), "gemini-test", Some(BAD));
    let client = format!("{client:?}");
    let wrapper = format!("{wrapper:?}");
    for outcome in [&client, &wrapper] {
        assert!(
            !outcome.contains("badheadermarker"),
            "credential echoed: {outcome}"
        );
    }
    assert!(
        client.contains("invalid credential header"),
        "fixed text: {client}"
    );
    assert!(
        wrapper.contains("invalid credential header"),
        "fixed text: {wrapper}"
    );
}

/// R3 (RED): a same-origin `/health` redirect whose `Location` carries user
/// information is refused (it would become a Basic authorization header).
#[test]
#[serial_test::serial(env)]
fn health_redirect_with_userinfo_refused() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    let location = format!(
        "http://user:redirectmarker@127.0.0.1:{}/ready-health",
        server.port()
    );
    let hop = server.mock(|when, then| {
        when.method(httpmock::Method::GET).path("/health");
        then.status(302).header("Location", location.as_str());
    });
    let target = server.mock(|when, then| {
        when.method(httpmock::Method::GET).path("/ready-health");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"status":"ok","model_loaded":true}"#);
    });
    let result = probe_generation_health(&model_config(&server.base_url()));
    hop.assert_calls(1);
    target.assert_calls(0);
    assert!(
        !matches!(result, HealthProbeResult::Ready { .. }),
        "userinfo redirect followed: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Codex round 3 regressions (0614 PR-3 round 4)
// ---------------------------------------------------------------------------

/// R4 (RED): provenance by repository identity. The main repository stores
/// its git directory separately (`git init --separate-git-dir`), so its
/// common git directory is not named `.git`. Invoked from a linked worktree, a
/// template in the main checkout belongs to the same repository and is
/// repository config.
#[test]
#[serial_test::serial(env)]
fn template_in_main_checkout_with_separate_git_dir_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let holder = tempfile::tempdir().expect("holder");
    // git rejects `\\?\` verbatim paths: give it plain paths.
    let main_plain = holder.path().join("main");
    let store_plain = holder.path().join("store").join("repo.git");
    let linked_plain = holder.path().join("linked");
    std::fs::create_dir_all(&main_plain).expect("mkdir main");
    std::fs::create_dir_all(holder.path().join("store")).expect("mkdir store");
    git(
        &main_plain,
        &[
            "init",
            "--quiet",
            "--separate-git-dir",
            &store_plain.to_string_lossy(),
        ],
    );
    std::fs::write(main_plain.join("README"), "x").expect("write");
    git(&main_plain, &["add", "README"]);
    git(&main_plain, &["commit", "--quiet", "-m", "fixture"]);
    git(
        &main_plain,
        &[
            "worktree",
            "add",
            "--quiet",
            &linked_plain.to_string_lossy(),
        ],
    );
    let main = main_plain.canonicalize().expect("canonical");
    let linked = linked_plain.canonicalize().expect("canonical");
    let template = main.join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let _override = TempEnv::set("LEDGERFUL_DEFAULT_CONFIG", &template.to_string_lossy());
    let _cwd = CwdGuard::enter(&linked);
    let state = tempfile::tempdir().expect("state");
    let layout = crate::state::layout::Layout::from_roots(
        camino::Utf8PathBuf::from_path_buf(linked.clone()).expect("utf8"),
        camino::Utf8PathBuf::from_path_buf(state.path().join(".ledgerful")).expect("utf8"),
    );

    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "template not loaded");
    let result = run_complete(&config.local_model);
    assert_eq!(
        remote.accepts(),
        0,
        "a template in the same repository's main checkout gained host authorization: {result:?}"
    );
}

/// R4 (RED): overlapping config loads never revoke a valid host origin
/// mid-load. One thread reloads a valid host config while another checks the
/// origin gate; every check sees the origin authorized (old or new set, never
/// an empty intermediate).
#[test]
#[serial_test::serial(env)]
fn overlapping_loads_never_revoke_valid_host_origin() {
    use crate::local_model::egress::{EgressCredential, authorize_origin};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let url = "http://model.test:4567".to_string();
    let (_home, _env) = user_home_with(Some(&local_model_toml(&url)));
    let (_repo, layout) = repo_layout(None);
    let _cwd = CwdGuard::enter(layout.root.as_std_path());
    crate::config::load::load_config(&layout).expect("first load");
    assert!(
        authorize_origin(&url, None, &EgressCredential::None).is_ok(),
        "host origin authorized after the first load"
    );

    let done = Arc::new(AtomicBool::new(false));
    let refusals = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let checker = {
        let (done, refusals, checks, url) =
            (done.clone(), refusals.clone(), checks.clone(), url.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                if authorize_origin(&url, None, &EgressCredential::None).is_err() {
                    refusals.fetch_add(1, Ordering::SeqCst);
                }
                checks.fetch_add(1, Ordering::SeqCst);
            }
        })
    };
    for _ in 0..300 {
        crate::config::load::load_config(&layout).expect("reload");
    }
    done.store(true, Ordering::SeqCst);
    checker.join().expect("checker");
    assert!(checks.load(Ordering::SeqCst) > 0, "checker did not run");
    assert_eq!(
        refusals.load(Ordering::SeqCst),
        0,
        "a valid host origin was revoked during an overlapping load ({} checks)",
        checks.load(Ordering::SeqCst)
    );
}

/// R4 CONTROL (DoD-20): an allowlisted custom origin is reached by
/// `ping_completions`.
#[test]
#[serial_test::serial(env)]
fn authorized_origin_reaches_listener_ping() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), true);
    let result = ping_completions(&model_config(&other.url()));
    assert!(other.probe.accepts() >= 1, "allowlisted origin: {result:?}");
}

/// R4 CONTROL (DoD-20): an allowlisted custom origin is reached by
/// `check_local_model`.
#[test]
#[serial_test::serial(env)]
fn authorized_origin_reaches_listener_check_local_model() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), true);
    let mut config = model_config(&other.url());
    config.embedding_model = "embed-test".to_string();
    let result = crate::embed::client::check_local_model(&config);
    assert!(
        other.probe.accepts() >= 1,
        "allowlisted origin: {:?}",
        result.map(|d| d.dimensions)
    );
}

/// R4 CONTROL (DoD-20): an allowlisted custom origin is reached by the
/// optional-embedding reachability check and counts as up.
#[test]
#[serial_test::serial(env)]
fn authorized_origin_reaches_listener_optional_embed() {
    let _iso = isolate_cloud_env();
    let other = OtherOrigin::new(ConnProbe::serve_model(), true);
    let down = crate::embed::client::optional_embed_tcp_down(&model_config(&other.url()));
    assert!(other.probe.accepts() >= 1, "allowlisted origin not probed");
    assert!(!down, "an allowlisted, listening origin must count as up");
}

// ---------------------------------------------------------------------------
// Codex round 4 regressions (0614 PR-3 round 5)
// ---------------------------------------------------------------------------

/// A main checkout whose git directory is stored separately
/// (`git init --separate-git-dir`) with one commit, plus a linked worktree.
/// Returns (holder, main, linked), canonical.
fn separate_git_dir_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let holder = tempfile::tempdir().expect("holder");
    // git rejects `\\?\` verbatim paths: give it plain paths.
    let main_plain = holder.path().join("main");
    let store_plain = holder.path().join("store").join("repo.git");
    let linked_plain = holder.path().join("linked");
    std::fs::create_dir_all(&main_plain).expect("mkdir main");
    std::fs::create_dir_all(holder.path().join("store")).expect("mkdir store");
    git(
        &main_plain,
        &[
            "init",
            "--quiet",
            "--separate-git-dir",
            &store_plain.to_string_lossy(),
        ],
    );
    std::fs::write(main_plain.join("README"), "x").expect("write");
    git(&main_plain, &["add", "README"]);
    git(&main_plain, &["commit", "--quiet", "-m", "fixture"]);
    git(
        &main_plain,
        &[
            "worktree",
            "add",
            "--quiet",
            &linked_plain.to_string_lossy(),
        ],
    );
    let main = main_plain.canonicalize().expect("canonical");
    let linked = linked_plain.canonicalize().expect("canonical");
    (holder, main, linked)
}

/// Load from `linked` with `template` selected and run a completion; returns
/// the remote listener's accepted connections.
fn template_accepts_from(linked: &Path, template: &Path, remote: &ConnProbe, url: &str) -> usize {
    let _override = TempEnv::set("LEDGERFUL_DEFAULT_CONFIG", &template.to_string_lossy());
    let _cwd = CwdGuard::enter(linked);
    let state = tempfile::tempdir().expect("state");
    let layout = crate::state::layout::Layout::from_roots(
        camino::Utf8PathBuf::from_path_buf(linked.to_path_buf()).expect("utf8"),
        camino::Utf8PathBuf::from_path_buf(state.path().join(".ledgerful")).expect("utf8"),
    );
    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "template not loaded");
    let _ = run_complete(&config.local_model);
    remote.accepts()
}

/// R5 (RED): a template inside an initialized submodule of the main checkout
/// belongs to the invocation's repository through an ancestor checkout.
#[test]
#[serial_test::serial(env)]
fn template_in_submodule_of_main_checkout_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (holder, main, linked) = separate_git_dir_fixture();
    let source_plain = holder.path().join("subsrc");
    std::fs::create_dir_all(&source_plain).expect("mkdir subsrc");
    git(&source_plain, &["init", "--quiet"]);
    std::fs::write(source_plain.join("README"), "s").expect("write");
    git(&source_plain, &["add", "README"]);
    git(&source_plain, &["commit", "--quiet", "-m", "sub"]);
    git(
        &main,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            &source_plain.to_string_lossy(),
            "sub",
        ],
    );
    let template = main.join("sub").join("cfg.toml");
    assert!(
        main.join("sub").join(".git").exists(),
        "submodule not initialized"
    );
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let accepts = template_accepts_from(&linked, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template in a submodule of the main checkout gained host authorization"
    );
}

/// R5: a template reached through a parent-directory junction (Unix: symlink)
/// that points into the main checkout is repository config.
#[test]
#[serial_test::serial(env)]
fn template_via_directory_link_into_main_checkout_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_holder, main, linked) = separate_git_dir_fixture();
    std::fs::create_dir_all(main.join("conf")).expect("mkdir conf");
    std::fs::write(main.join("conf").join("cfg.toml"), local_model_toml(&url)).expect("write");
    let outside = tempfile::tempdir().expect("outside");
    let link = outside.path().join("conf-link");
    if !make_dir_link(&link, &main.join("conf")) {
        eprintln!(
            "SKIP template_via_directory_link_into_main_checkout_is_repo_config: cannot create a directory link"
        );
        return;
    }
    let template = link.join("cfg.toml");
    let accepts = template_accepts_from(&linked, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template reached through a link into the main checkout gained host authorization"
    );
}

/// R5 CONTROL: a template under an unrelated repository (a dotfiles
/// repository at the home directory) stays host-controlled.
#[test]
#[serial_test::serial(env)]
fn template_in_unrelated_home_repository_stays_host_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (home, _env) = user_home_with(Some(&local_model_toml(&url)));
    git(home.path(), &["init", "--quiet"]);
    git(home.path(), &["add", "--all"]);
    git(home.path(), &["commit", "--quiet", "-m", "dotfiles"]);
    let (_repo, layout) = repo_layout(None);
    let _cwd = CwdGuard::enter(layout.root.as_std_path());
    let config = crate::config::load::load_config(&layout).expect("load config");
    assert_eq!(config.local_model.base_url, url, "user config not loaded");
    let result = run_complete(&config.local_model);
    assert!(
        remote.accepts() >= 1,
        "a template in an unrelated dotfiles repository lost host authorization: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// 0629: the default config template open through the normal config load (Unix)
// ---------------------------------------------------------------------------

#[cfg(unix)]
const TEMPLATE_HOST_URL: &str = "http://model.test:18081";
#[cfg(unix)]
const TEMPLATE_REPO_URL: &str = "http://model.test:18082";

/// A temp repository with `conf/cfg.toml` naming [`TEMPLATE_REPO_URL`] and, outside it,
/// `host/cfg.toml` naming [`TEMPLATE_HOST_URL`] selected through `LEDGERFUL_DEFAULT_CONFIG`.
/// The working directory is the repository root.
#[cfg(unix)]
struct TemplateLoad {
    // Field order is drop order: restore the working directory and the selected template
    // before the other environment guards and the temp directories.
    _cwd: CwdGuard,
    _selected: TempEnv,
    _env: Vec<TempEnv>,
    _home: tempfile::TempDir,
    layout: crate::state::layout::Layout,
    _repo: tempfile::TempDir,
    outside: PathBuf,
    _outside: tempfile::TempDir,
}

#[cfg(unix)]
impl TemplateLoad {
    fn new() -> Self {
        let (home, mut env) = user_home_with(None);
        env.extend(isolate_cloud_env());
        let outside_tmp = tempfile::tempdir().expect("outside");
        let outside = outside_tmp
            .path()
            .canonicalize()
            .expect("canonical outside");
        std::fs::create_dir_all(outside.join("host")).expect("mkdir host");
        std::fs::write(
            outside.join("host").join("cfg.toml"),
            local_model_toml(TEMPLATE_HOST_URL),
        )
        .expect("write host template");
        let (repo, layout) = repo_layout(None);
        let conf = layout.root.as_std_path().join("conf");
        std::fs::create_dir_all(&conf).expect("mkdir conf");
        std::fs::write(conf.join("cfg.toml"), local_model_toml(TEMPLATE_REPO_URL))
            .expect("write repo template");
        let selected = TempEnv::set(
            "LEDGERFUL_DEFAULT_CONFIG",
            &outside.join("host").join("cfg.toml").to_string_lossy(),
        );
        let cwd = CwdGuard::enter(layout.root.as_std_path());
        Self {
            _cwd: cwd,
            _selected: selected,
            _env: env,
            _home: home,
            layout,
            _repo: repo,
            outside,
            _outside: outside_tmp,
        }
    }

    fn load(&self) -> (crate::config::model::Config, Vec<String>) {
        let ((config, _unknown), host_urls) =
            crate::config::load::load_config_and_host_urls(&self.layout, &Default::default())
                .expect("load config");
        (config, host_urls)
    }

    /// Make the state directory a path that cannot be a directory; the config file below it
    /// then does not exist, so the load reaches the default template.
    fn state_dir_at(&mut self, path: PathBuf) {
        self.layout.state_dir = camino::Utf8PathBuf::from_path_buf(path).expect("utf8 state dir");
        assert!(
            !self.layout.config_file().as_std_path().exists(),
            "precondition: no repository config file"
        );
    }
}

/// A template refused at open time contributes no host origin and is still read, as
/// repository configuration.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn open_host_template_refusal_registers_no_host_origin() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let fixture = TemplateLoad::new();
    let outside = fixture.outside.clone();
    let conf = fixture.layout.root.as_std_path().join("conf");
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    crate::config::load::open_host_template_hook::set(move || {
        std::fs::rename(outside.join("host"), outside.join("host.aside")).expect("move host aside");
        std::os::unix::fs::symlink(&conf, outside.join("host")).expect("link host");
        flag.store(true, Ordering::SeqCst);
    });
    let (config, host_urls) = fixture.load();
    assert!(ran.load(Ordering::SeqCst), "the swap hook did not run");
    assert!(
        host_urls.is_empty(),
        "a refused template registered host origins: {host_urls:?}"
    );
    assert_eq!(config.local_model.base_url, TEMPLATE_REPO_URL);
}

/// Control: a template outside the repository registers its model URL as a host origin.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn open_host_template_acceptance_registers_the_host_origin() {
    let fixture = TemplateLoad::new();
    let (config, host_urls) = fixture.load();
    assert_eq!(host_urls, vec![TEMPLATE_HOST_URL.to_string()]);
    assert_eq!(config.local_model.base_url, TEMPLATE_HOST_URL);
}

/// A repository root that exists but cannot be held as a directory makes the roots
/// indeterminate: the template contributes no host origin and is read as repository config.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn open_host_template_indeterminate_root_registers_no_host_origin() {
    let mut fixture = TemplateLoad::new();
    let state_file = fixture.layout.root.as_std_path().join("state-file");
    std::fs::write(&state_file, "x").expect("write state file");
    fixture.state_dir_at(state_file);
    let (config, host_urls) = fixture.load();
    assert!(
        host_urls.is_empty(),
        "an indeterminate root still registered host origins: {host_urls:?}"
    );
    assert_eq!(config.local_model.base_url, TEMPLATE_HOST_URL);
}

/// A repository root whose resolution fails for a reason other than absence makes the
/// roots indeterminate: the template contributes no host origin and is read as repository
/// config.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn open_host_template_unresolvable_root_registers_no_host_origin() {
    let mut fixture = TemplateLoad::new();
    let state_file = fixture.layout.root.as_std_path().join("state-file");
    std::fs::write(&state_file, "x").expect("write state file");
    let below_file = state_file.join("sub");
    let err = std::fs::metadata(&below_file).expect_err("precondition: unresolvable root");
    assert_ne!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "precondition: the root must fail for a reason other than absence"
    );
    fixture.state_dir_at(below_file);
    let (config, host_urls) = fixture.load();
    assert!(
        host_urls.is_empty(),
        "an unresolvable root still registered host origins: {host_urls:?}"
    );
    assert_eq!(config.local_model.base_url, TEMPLATE_HOST_URL);
}

/// R5 (RED): a config load that started earlier but finishes later never
/// republishes its older origin set. Load A (template naming X) starts, load B
/// (template without X) starts and publishes, then A finishes: X stays
/// refused.
#[test]
#[serial_test::serial(env)]
fn stale_load_finishing_late_never_republishes_origin() {
    use crate::local_model::egress::{EgressCredential, authorize_origin, begin_host_config_load};
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (home, _env) = user_home_with(Some(&local_model_toml(&url)));
    let (_repo, layout) = repo_layout(None);
    let _cwd = CwdGuard::enter(layout.root.as_std_path());

    // Load A starts and reads the old template (names X), but has not
    // published yet.
    let seq_a = begin_host_config_load();
    let loaded_a = crate::config::load::load_config_and_host_urls(&layout, &Default::default())
        .expect("load A");
    // Load B starts later, reads the new template (no X) and publishes.
    std::fs::write(
        home.path().join(".ledgerful").join("default-config.toml"),
        local_model_toml("http://127.0.0.1:9"),
    )
    .expect("rewrite user config");
    crate::config::load::load_config(&layout).expect("load B");
    assert!(
        authorize_origin(&url, None, &EgressCredential::None).is_err(),
        "load B dropped X"
    );
    // Load A finishes late.
    let (config_a, _) = crate::config::load::publish_loaded(seq_a, None, Ok(loaded_a))
        .expect("A returns its config");
    assert_eq!(config_a.local_model.base_url, url);
    assert!(
        authorize_origin(&url, None, &EgressCredential::None).is_err(),
        "a stale load republished an origin dropped by a newer load"
    );
    let result = run_complete(&config_a.local_model);
    assert_eq!(remote.accepts(), 0, "stale origin reached: {result:?}");
}

// ---------------------------------------------------------------------------
// Codex round 5 regressions (0614 PR-3 round 6)
// ---------------------------------------------------------------------------

/// Common setup: an invocation repository unrelated to the template, and a
/// template directory outside it. Returns (invocation repo guard, invocation
/// root, template dir guard).
fn unrelated_invocation_and_template_dir() -> (tempfile::TempDir, PathBuf, tempfile::TempDir) {
    let (repo, layout) = repo_layout(None);
    let root = layout.root.as_std_path().to_path_buf();
    let outside = tempfile::tempdir().expect("outside");
    (repo, root, outside)
}

/// A `.git` file in `dir` naming a fabricated git directory `G` (with
/// `HEAD`) whose `commondir` is written by `commondir`. Returns `G`.
fn fake_linked_checkout(dir: &Path, commondir: impl FnOnce(&Path)) -> PathBuf {
    let git_dir = dir.join("fake-gitdir");
    std::fs::create_dir_all(&git_dir).expect("mkdir gitdir");
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    commondir(&git_dir);
    let git_dir = git_dir.canonicalize().expect("canonical");
    std::fs::write(
        dir.join(".git"),
        format!("gitdir: {}\n", git_dir.to_string_lossy()),
    )
    .expect("write .git");
    git_dir
}

/// R6 (RED): a template whose enclosing checkout has a `commondir` naming a
/// missing directory is indeterminate and never host-controlled (no fallback
/// to the per-worktree git directory).
#[test]
#[serial_test::serial(env)]
fn template_checkout_commondir_missing_target_not_host_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_repo, root, outside) = unrelated_invocation_and_template_dir();
    fake_linked_checkout(outside.path(), |git_dir| {
        std::fs::write(git_dir.join("commondir"), "../missing-common\n").expect("commondir");
    });
    let template = outside.path().join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let accepts = template_accepts_from(&root, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template under a checkout with an unresolvable commondir gained host authorization"
    );
}

/// R6 (RED): a present but unreadable `commondir` (a directory where a file is
/// expected) is indeterminate and never host-controlled.
#[test]
#[serial_test::serial(env)]
fn template_checkout_commondir_unreadable_not_host_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_repo, root, outside) = unrelated_invocation_and_template_dir();
    fake_linked_checkout(outside.path(), |git_dir| {
        std::fs::create_dir_all(git_dir.join("commondir")).expect("commondir dir");
    });
    let template = outside.path().join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let accepts = template_accepts_from(&root, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template under a checkout with an unreadable commondir gained host authorization"
    );
}

/// R6: a `.git` file that cannot be read (held open without sharing on
/// Windows; mode 000 on Unix) is indeterminate and never host-controlled.
#[test]
#[serial_test::serial(env)]
fn template_under_unreadable_dot_git_not_host_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_repo, root, outside) = unrelated_invocation_and_template_dir();
    let dot_git = outside.path().join(".git");
    std::fs::write(&dot_git, "gitdir: elsewhere\n").expect("write .git");
    let template = outside.path().join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    #[cfg(windows)]
    let _lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&dot_git)
            .expect("lock .git")
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dot_git, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
    }
    if std::fs::read_to_string(&dot_git).is_ok() {
        eprintln!("SKIP template_under_unreadable_dot_git_not_host_config: .git still readable");
        return;
    }
    let accepts = template_accepts_from(&root, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template under an unreadable .git gained host authorization"
    );
}

/// R6: invoked from a linked worktree, a template reached through a link in
/// the main checkout (separate git dir) that points outward, outside every
/// repository, is repository config: the lexical path lies in the main
/// checkout.
#[test]
#[serial_test::serial(env)]
fn template_via_outward_link_from_main_checkout_is_repo_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_holder, main, linked) = separate_git_dir_fixture();
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(outside.path().join("cfg.toml"), local_model_toml(&url)).expect("write");
    let link = main.join("out");
    if !make_dir_link(&link, outside.path()) {
        eprintln!(
            "SKIP template_via_outward_link_from_main_checkout_is_repo_config: cannot create a directory link"
        );
        return;
    }
    let template = link.join("cfg.toml");
    let accepts = template_accepts_from(&linked, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template reached through an outward link from the main checkout gained host authorization"
    );
}

// ---------------------------------------------------------------------------
// Codex round 6 regressions (0614 PR-3 round 7)
// ---------------------------------------------------------------------------

/// R7 (RED): an empty `commondir` marker is indeterminate (it must not
/// resolve to the per-worktree git directory) and never host-controlled.
#[test]
#[serial_test::serial(env)]
fn template_checkout_commondir_empty_not_host_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_repo, root, outside) = unrelated_invocation_and_template_dir();
    fake_linked_checkout(outside.path(), |git_dir| {
        std::fs::write(git_dir.join("commondir"), "").expect("commondir");
    });
    let template = outside.path().join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let accepts = template_accepts_from(&root, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template under a checkout with an empty commondir gained host authorization"
    );
}

/// R7 (RED): a dangling `commondir` link (Windows junction, Unix symlink) is a
/// present marker, so it is indeterminate and never host-controlled (it must
/// not read as an absent marker).
#[test]
#[serial_test::serial(env)]
fn template_checkout_commondir_dangling_link_not_host_config() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let (_repo, root, outside) = unrelated_invocation_and_template_dir();
    let mut linked_ok = false;
    fake_linked_checkout(outside.path(), |git_dir| {
        let target = git_dir.with_file_name("missing-common-target");
        linked_ok = make_dir_link(&git_dir.join("commondir"), &target);
    });
    if !linked_ok {
        eprintln!(
            "SKIP template_checkout_commondir_dangling_link_not_host_config: cannot create a dangling link"
        );
        return;
    }
    let template = outside.path().join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let accepts = template_accepts_from(&root, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template under a checkout with a dangling commondir link gained host authorization"
    );
}

/// R7 (RED): invoked from a linked worktree whose `.git` file is indeterminate
/// (its `gitdir:` names a missing directory), no template is host-controlled:
/// a template in the main checkout gets 0 connections.
#[test]
#[serial_test::serial(env)]
fn indeterminate_invocation_checkout_denies_host_template() {
    let _iso = isolate_cloud_env();
    let _registry = HostConfigOrigins::reset();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink).with_test_resolver("model.test");
    let remote = ConnProbe::serve_model();
    let url = format!("http://model.test:{}", remote.port());
    let (_home, _env) = user_home_with(None);
    let holder = tempfile::tempdir().expect("holder");
    let main_plain = holder.path().join("main");
    let linked_plain = holder.path().join("linked");
    std::fs::create_dir_all(&main_plain).expect("mkdir main");
    git(&main_plain, &["init", "--quiet"]);
    std::fs::write(main_plain.join("README"), "x").expect("write");
    git(&main_plain, &["add", "README"]);
    git(&main_plain, &["commit", "--quiet", "-m", "fixture"]);
    git(
        &main_plain,
        &[
            "worktree",
            "add",
            "--quiet",
            &linked_plain.to_string_lossy(),
        ],
    );
    let main = main_plain.canonicalize().expect("canonical");
    let linked = linked_plain.canonicalize().expect("canonical");
    std::fs::write(
        linked.join(".git"),
        format!(
            "gitdir: {}\n",
            holder.path().join("missing-gitdir").to_string_lossy()
        ),
    )
    .expect("break linked .git");
    let template = main.join("cfg.toml");
    std::fs::write(&template, local_model_toml(&url)).expect("write template");
    let accepts = template_accepts_from(&linked, &template, &remote, &url);
    assert_eq!(
        accepts, 0,
        "a template gained host authorization although the invocation checkout is indeterminate"
    );
}

/// 0773: `doctor` and `config verify` name the service that answers, and
/// never a cloud service as local.
#[test]
#[serial_test::serial(env)]
fn doctor_and_config_verify_name_the_service_that_answers() {
    use crate::config::machine::AnswersMode;
    use crate::config::model::Provider;
    use crate::local_model::egress::override_answers;
    let _iso = isolate_cloud_env();
    let sink = ConnProbe::serve_model();
    let _origins = loopback_builtins(&sink);
    let plain = tempfile::tempdir().expect("tempdir");
    git(plain.path(), &["init", "--quiet"]);
    let _cwd = CwdGuard::enter(plain.path());

    let surfaces = |config: &crate::config::model::Config| {
        let rendered = crate::commands::config_verify::render_verify_report(
            config,
            true,
            Some("backend"),
            true,
        )
        .expect("verify");
        let json: serde_json::Value = serde_json::from_str(&rendered).expect("json");
        let row = |label: &str| {
            json[0]["rows"]
                .as_array()
                .expect("rows")
                .iter()
                .find(|row| row["label"] == label)
                .and_then(|row| row["value"].as_str())
                .map(str::to_string)
        };
        (
            crate::commands::doctor::format_active_ask_backend(config),
            row("type").expect("type"),
            row("api_key_status"),
        )
    };
    let expect = |config: &crate::config::model::Config, doctor: &str, kind: &str, key| {
        let key: Option<&str> = key;
        assert_eq!(
            surfaces(config),
            (
                doctor.to_string(),
                kind.to_string(),
                key.map(str::to_string)
            )
        );
    };
    let cloud = |provider| AnswersMode::Cloud {
        provider,
        model: None,
    };
    let present = Some("API key present");
    let missing = Some("API key or settings missing");
    let bare = crate::config::model::Config::default();
    let mut local = crate::config::model::Config::default();
    local.local_model.base_url = "http://user:secret@127.0.0.1:8081".to_string();

    // Nothing is set up: no service is named.
    let none = "None (set one with `ledgerful config models`)";
    expect(&bare, none, "None", None);
    expect(&local, "Local (127.0.0.1)", "Local", None);

    // The machine's choice, also over a project with a local server or a list.
    let mut listed = local.clone();
    listed.ask.providers.priority = vec![crate::config::model::ProviderEntry {
        backend: Provider::Gemini,
        model: None,
        timeout_secs: None,
        api_key_env: None,
        base_url: None,
    }];
    for config in [&bare, &local, &listed] {
        let _off = override_answers(AnswersMode::Off);
        expect(config, "Off (this machine's setting)", "Off", None);
    }
    for config in [&bare, &local, &listed] {
        let _chosen = override_answers(cloud(Provider::OpenRouter));
        expect(
            config,
            "OpenRouter (Cloud, key or settings missing)",
            "OpenRouter",
            missing,
        );
    }
    {
        let _chosen = override_answers(cloud(Provider::OllamaCloud));
        expect(
            &local,
            "OllamaCloud (Cloud, key or settings missing)",
            "OllamaCloud",
            missing,
        );
    }
    {
        let _chosen = override_answers(cloud(Provider::Gemini));
        expect(
            &bare,
            "Gemini (Cloud, key or settings missing)",
            "Gemini",
            missing,
        );
    }
    {
        let _chosen = override_answers(AnswersMode::Local);
        expect(&local, "Local (127.0.0.1)", "Local", None);
        expect(&bare, none, "None", None);
    }

    // A project list without a machine choice: a local server comes first (0747).
    assert_eq!(surfaces(&listed).1, "Local");
    let mut only_listed = listed.clone();
    only_listed.local_model.base_url.clear();
    only_listed.ask.providers.priority.insert(
        0,
        crate::config::model::ProviderEntry {
            backend: Provider::OpenRouter,
            ..only_listed.ask.providers.priority[0].clone()
        },
    );
    expect(
        &only_listed,
        "OpenRouter \u{2192} Gemini",
        "OpenRouter \u{2192} Gemini",
        None,
    );
    {
        // Gemini also answers where the project prefers a local model.
        let _key = TempEnv::set("GEMINI_API_KEY", DUMMY_GEMINI_KEY);
        let mut prefers_local = bare.clone();
        for prefer in [false, true] {
            prefers_local.local_model.prefer_local = prefer;
            expect(&prefers_local, "Gemini (Cloud)", "Gemini", present);
        }
    }

    // Only a cloud key: that service answers, so it is not called local.
    let _key = TempEnv::set("OPENROUTER_API_KEY", DUMMY_OPENROUTER_KEY);
    expect(&bare, "OpenRouter (Cloud)", "OpenRouter", present);
    // A list that names only a local model is not answered by the cloud.
    let mut only_local = bare.clone();
    only_local.ask.providers.priority = vec![crate::config::model::ProviderEntry {
        backend: Provider::Local,
        ..listed.ask.providers.priority[0].clone()
    }];
    expect(&only_local, "Local, not set up", "Local, not set up", None);
    // A configured local server is not replaced by the cloud.
    expect(&local, "Local (127.0.0.1)", "Local", None);
    {
        let _chosen = override_answers(cloud(Provider::OpenRouter));
        expect(&local, "OpenRouter (Cloud)", "OpenRouter", present);
    }
    // Ollama Cloud is asked before OpenRouter.
    let mut ollama = bare.clone();
    ollama.local_model.ollama_cloud_url = Some("https://api.ollama.com".to_string());
    ollama.local_model.ollama_cloud_model = Some("some-model".to_string());
    ollama.local_model.ollama_cloud_api_key = Some(DUMMY_OLLAMA_KEY.to_string());
    expect(&ollama, "OllamaCloud (Cloud)", "OllamaCloud", present);
}
