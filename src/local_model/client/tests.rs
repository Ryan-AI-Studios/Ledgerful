use super::*;
use crate::config::model::LocalModelConfig;
use crate::local_model::cloud_policy::CloudPolicy;
use httpmock::prelude::*;
use std::time::Duration;

mod env_guard {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/integration/common/env_guard.rs"
    ));
}
use env_guard::TempEnv;

#[test]
#[serial_test::serial(env)]
fn test_cloud_fallback_env_blank() {
    let key = "NONEXISTENT_BLANK_KEY_TEST";
    let _blank = TempEnv::set(key, "   ");
    assert!(
        crate::config::model::credentials::CredentialResolver::from_process()
            .key(key)
            .is_none()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_cloud_fallback_env_missing() {
    assert!(
        crate::config::model::credentials::CredentialResolver::from_process()
            .key("DEFINITELY_MISSING_KEY")
            .is_none()
    );
}

/// A loopback URL whose port nothing listens on. Not `127.0.0.1:1`: under WSL
/// mirrored networking ports 1, 2 and 9 hang to the client timeout instead of
/// refusing, which breaks the fail-fast assertions.
fn refused_local_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn test_config(base_url: &str) -> LocalModelConfig {
    // Isolate from this repo's real `.env` (which may have real OpenRouter/Gemini
    // keys for manual use) so the credential resolver can't make these tests flaky.
    // Legitimate: chdir to OS temp so tests ignore the repo's real .env.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        let _ = std::env::set_current_dir(tmp);
    }
    LocalModelConfig {
        base_url: base_url.to_string(),
        embedding_url: None,
        generation_url: None,
        generation_model: "test-model".to_string(),
        timeout_secs: 30,
        ..LocalModelConfig::default()
    }
}

/// Clear process cloud credentials/policy so local-only assertions are not
/// masked by OpenRouter/Gemini fallback or Forbidden policy races.
/// Hold the returned guards for the duration of the test.
fn isolate_cloud_env() -> Vec<env_guard::TempEnv> {
    vec![
        env_guard::TempEnv::remove("GEMINI_API_KEY"),
        env_guard::TempEnv::remove("OPENROUTER_API_KEY"),
        env_guard::TempEnv::remove("OLLAMA_CLOUD_API_KEY"),
        env_guard::TempEnv::remove(crate::local_model::cloud_policy::CLOUD_POLICY_ENV),
        env_guard::TempEnv::remove(crate::util::network::NO_NETWORK_ENV),
        env_guard::TempEnv::remove("OPENROUTER_BASE_URL"),
        env_guard::TempEnv::remove("OPENROUTER_MODEL"),
        env_guard::TempEnv::remove("OLLAMA_API_KEY"),
        env_guard::TempEnv::remove("OLLAMA_CLOUD_URL"),
        env_guard::TempEnv::remove("OLLAMA_CLOUD_MODEL"),
        env_guard::TempEnv::remove("LEDGERFUL_LOCAL_MODEL_URL"),
        env_guard::TempEnv::remove("LEDGERFUL_LOCAL_GENERATION_URL"),
        env_guard::TempEnv::remove("LEDGERFUL_LOCAL_EMBEDDING_URL"),
        env_guard::TempEnv::remove("LEDGERFUL_MODEL_ALLOWED_ORIGINS"),
        env_guard::TempEnv::remove("LEDGERFUL_OPENROUTER_ENDPOINT_KEY"),
        env_guard::TempEnv::remove("LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY"),
    ]
}

fn test_messages() -> Vec<ChatMessage> {
    vec![
        ChatMessage {
            role: "system".to_string(),
            content: "You are a helpful assistant.".to_string(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: "Hello!".to_string(),
        },
    ]
}

/// 0158 DoD-3: Local mock delay >5s and < effective must succeed
/// (no 5s probe / 500ms precheck kill).
#[test]
#[serial_test::serial(env)]
fn complete_local_survives_delay_over_five_seconds() {
    use std::time::Instant;

    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .delay(Duration::from_secs(8))
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{"message": {"content": "cold-ok"}}]
            }));
    });

    let mut config = test_config(&server.base_url());
    config.timeout_secs = 15;
    let start = Instant::now();
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(15),
    );
    let elapsed = start.elapsed();
    assert!(
        result.is_ok(),
        "delay 8s under 15s budget must succeed: {result:?}"
    );
    assert_eq!(result.unwrap().trim(), "cold-ok");
    assert!(
        elapsed >= Duration::from_secs(7),
        "expected ~8s delay, got {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(14),
        "expected under effective, got {elapsed:?}"
    );
}

/// 0158 DoD-4: closed-port Local fails fast (no ~300s wait).
#[test]
#[serial_test::serial(env)]
fn complete_closed_port_local_fails_fast() {
    use std::time::Instant;

    let _iso = isolate_cloud_env();
    let mut config = test_config(&refused_local_url());
    config.timeout_secs = 300;
    let start = Instant::now();
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None, // omitted CLI → would be 300 primary, but refused is immediate
    );
    let elapsed = start.elapsed();
    assert!(result.is_err(), "expected unreachable, got: {result:?}");
    let err = result.unwrap_err();
    assert!(
        err.to_lowercase().contains("unreachable")
            || err.to_lowercase().contains("refused")
            || err.to_lowercase().contains("not reachable"),
        "expected unreachable/refused, got: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "closed port must not wait local budget, got {elapsed:?}"
    );
}

/// 0158 M2: when CLI override is None, cloud fallback uses ≤15-class budget,
/// not local 300.
#[test]
#[serial_test::serial(env)]
fn complete_cloud_fallback_uses_short_budget_when_override_none() {
    use env_guard::TempEnv;
    use std::time::Instant;

    let openrouter = MockServer::start();
    openrouter.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .delay(Duration::from_secs(20))
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{"message": {"content": "too-slow"}}]
            }));
    });

    let _gem = TempEnv::remove("GEMINI_API_KEY");
    let _or = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _orm = TempEnv::set("OPENROUTER_MODEL", "test/model");
    let _orb = TempEnv::set("OPENROUTER_BASE_URL", &openrouter.base_url());

    let mut config = test_config(&refused_local_url()); // local unreachable
    config.timeout_secs = 300;

    let _explicit = crate::local_model::egress::allow_explicit_cloud(
        crate::config::model::Provider::OpenRouter,
    );
    let start = Instant::now();
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None, // omitted → cloud fallback 15s class
    );
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "expected cloud timeout/fail, got: {result:?}"
    );
    // Must finish well under local 300s; cloud arm is 15 + connect buffer.
    assert!(
        elapsed < Duration::from_secs(25),
        "cloud fallback must not inherit 300s local budget, got {elapsed:?}"
    );
    assert!(
        elapsed >= Duration::from_secs(10),
        "expected cloud arm to run ~15s class, got {elapsed:?}"
    );
}

/// 0158 H1: Gemini cloud-fallback arm uses short M2 budget when override is None
/// (not default GeminiConfig / not .max(300) floor).
#[test]
fn gemini_fallback_budget_is_short_when_override_none() {
    use super::gemini::gemini_read_timeout_secs;
    use crate::config::model::GeminiConfig;

    // Mirrors complete_with_options Gemini arm wiring when CLI override is None.
    let cloud_timeout = DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS;
    let fallback = GeminiConfig {
        api_key: Some("test-key-not-real".to_string()),
        timeout_secs: Some(cloud_timeout),
        ..Default::default()
    };
    assert_eq!(cloud_timeout, 15);
    assert_eq!(gemini_read_timeout_secs(&fallback), 15);
    // Explicit override N must also win (same as OR/OC).
    let explicit = GeminiConfig {
        api_key: Some("test-key-not-real".to_string()),
        timeout_secs: Some(3),
        ..Default::default()
    };
    assert_eq!(gemini_read_timeout_secs(&explicit), 3);
    // Unset config (primary-class) stays 120, not 300.
    assert_eq!(gemini_read_timeout_secs(&GeminiConfig::default()), 120);
}

#[test]
#[serial_test::serial(env)]
fn complete_success() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [
                    {
                        "message": {
                            "content": "Hello! How can I help you today?"
                        }
                    }
                ]
            }));
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(result, "Hello! How can I help you today?");
}

#[test]
#[serial_test::serial(env)]
fn complete_503_retry() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(503).body("Service Unavailable");
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("503"));
    // Verify retry happened: 2 calls total
    assert_eq!(mock.calls(), 2);
}

#[test]
#[serial_test::serial(env)]
fn complete_429_rate_limited() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(429).body("Too Many Requests");
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("rate limited"));
}

#[test]
#[serial_test::serial(env)]
fn complete_other_status_error() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(500).body("Internal Server Error");
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("500"));
    assert!(err.contains("Internal Server Error"));
}

#[test]
#[serial_test::serial(env)]
fn complete_connection_refused() {
    let _iso = isolate_cloud_env();
    let config = test_config(&refused_local_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("is unreachable"));
}

#[test]
#[serial_test::serial(env)]
fn complete_empty_choices() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": []
            }));
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("No completion choices"));
}

#[test]
#[serial_test::serial(env)]
fn complete_empty_url() {
    let _iso = isolate_cloud_env();
    let config = test_config("");
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("is not configured"));
}

#[test]
#[serial_test::serial(env)]
fn completions_ping_success() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{"message": {"content": "hi"}}]
            }));
    });
    let config = test_config(&server.base_url());
    let result = ping_completions(&config);
    assert!(result.is_ok(), "expected Ok, got: {:?}", result);
    assert_eq!(result.unwrap(), "test-model");
}

#[test]
fn completions_ping_transport_failure() {
    let config = test_config(&refused_local_url());
    let result = ping_completions(&config);
    assert!(result.is_err());
    assert!(!result.unwrap_err().is_empty(), "error should not be empty");
}

#[test]
#[serial_test::serial(env)]
fn completions_ping_non_200() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(503).body("Service Unavailable");
    });
    let config = test_config(&server.base_url());
    let result = ping_completions(&config);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("503"), "expected '503' in: {err}");
}

#[test]
#[serial_test::serial(env)]
fn transport_error_includes_cause() {
    let _iso = isolate_cloud_env();
    // Use a port that nothing is listening on
    let config = test_config(&refused_local_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.contains("is unreachable"),
        "expected 'is unreachable' in: {err}"
    );
}

/// U22.1 (red): proves the timeout override is honored. The mock delays
/// 5 seconds; with a 1-second override the call must abort with a
/// "timed out" error and return well before the mock would have responded.
#[test]
#[serial_test::serial(env)]
fn complete_timeout_override_fires() {
    use std::time::Instant;

    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .delay(std::time::Duration::from_secs(5))
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{"message": {"content": "too late"}}]
            }));
    });

    let config = test_config(&server.base_url());
    let start = Instant::now();
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(1),
    );
    let elapsed = start.elapsed();

    assert!(result.is_err(), "expected timeout error, got: {result:?}");
    let err = result.unwrap_err();
    assert!(
        err.contains("timed out"),
        "expected 'timed out' in error, got: {err}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "expected <3s, got {elapsed:?}"
    );
}

/// U17.3: a fast full response must complete when the first-byte wrapper is
/// active. This exercises the success path of
/// `complete_with_first_byte_timeout` end-to-end with a real HTTP server.
#[test]
#[serial_test::serial(env)]
fn complete_first_byte_timeout_fast_response_succeeds() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{"message": {"content": "fast but timed"}}]
            }));
    });

    let config = test_config(&server.base_url());
    let result = complete_with_first_byte_timeout(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
        None,
    );
    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert_eq!(result.unwrap(), "fast but timed");
}

/// U22.1 (red): when the override is None the call should still succeed
/// (and fall back to the config-provided timeout_secs, which is 30s here
/// — long enough to outlast the mock's 100ms response).
#[test]
#[serial_test::serial(env)]
fn complete_timeout_override_none_falls_back_to_config() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{"message": {"content": "fast"}}]
            }));
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_ok(), "expected Ok, got: {result:?}");
    assert_eq!(result.unwrap(), "fast");
}

#[test]
#[serial_test::serial(env)]
fn complete_ollama_cloud_only_on_an_explicit_choice_with_auth() {
    // Clear Forbidden policy so Ollama Cloud fallback is allowed.
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions")
            .header("Authorization", "Bearer test-token")
            .json_body_includes(r#"{"model":"minimax-m3:cloud"}"#);
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [
                    {
                        "message": {
                            "content": "cloud response"
                        }
                    }
                ]
            }));
    });

    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&server.base_url());
    let config = LocalModelConfig {
        base_url: refused_local_url(),
        ollama_cloud_url: Some(server.base_url()),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("minimax-m3:cloud".to_string()),
        ..test_config("")
    };

    let refused = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .expect_err("a failed local model must not reach the cloud");
    assert!(
        refused.contains("--answers cloud --provider ollama_cloud"),
        "{refused}"
    );
    assert!(refused.contains("ask --backend ollama-cloud"), "{refused}");
    assert_eq!(mock.calls(), 0);

    let _explicit = crate::local_model::egress::allow_explicit_cloud(
        crate::config::model::Provider::OllamaCloud,
    );
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(result, "cloud response");
    assert_eq!(mock.calls(), 1);
}

#[test]
#[serial_test::serial(env)]
fn complete_strips_ollama_run_prefix_from_cloud_model() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions")
            .header("Authorization", "Bearer test-token")
            .json_body_includes(r#"{"model":"minimax-m3:cloud"}"#);
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [
                    {
                        "message": {
                            "content": "cloud response"
                        }
                    }
                ]
            }));
    });

    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&server.base_url());
    let config = LocalModelConfig {
        base_url: String::new(),
        ollama_cloud_url: Some(server.base_url()),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("ollama run minimax-m3:cloud".to_string()),
        ..test_config("")
    };

    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(result, "cloud response");
    assert_eq!(mock.calls(), 1);
}

#[test]
#[serial_test::serial(env)]
fn test_detect_endpoint_kind_openai() {
    assert_eq!(
        detect_endpoint_kind("https://ollama.com"),
        EndpointKind::OpenAICompatible
    );
    assert_eq!(
        detect_endpoint_kind("https://ollama.com/"),
        EndpointKind::OpenAICompatible
    );
    assert_eq!(
        detect_endpoint_kind("http://localhost:11434/v1"),
        EndpointKind::OpenAICompatible
    );
}

#[test]
#[serial_test::serial(env)]
fn test_detect_endpoint_kind_native() {
    assert_eq!(
        detect_endpoint_kind("https://ollama.com/api"),
        EndpointKind::OllamaNative
    );
    assert_eq!(
        detect_endpoint_kind("https://ollama.com/api/"),
        EndpointKind::OllamaNative
    );
    assert_eq!(
        detect_endpoint_kind("http://localhost:11434/api"),
        EndpointKind::OllamaNative
    );
    assert_eq!(
        detect_endpoint_kind("https://api.ollama.com"),
        EndpointKind::OllamaNative
    );
}

#[test]
fn test_api_dot_ollama_com_uses_native_api_chat() {
    let target = completion_target("https://api.ollama.com");
    assert_eq!(target.kind, EndpointKind::OllamaNative);
    assert_eq!(target.url, "https://api.ollama.com/api/chat");
}

#[test]
fn test_check_base_url_warning_malformed_api_v1() {
    let warning = check_base_url_warnings("https://ollama.com/api/v1", EndpointKind::OllamaNative);
    assert!(warning.is_some());
    assert!(warning.unwrap().contains("Unsupported Ollama URL shape"));
}

#[test]
#[serial_test::serial(env)]
fn test_check_base_url_no_warning_for_valid() {
    assert!(
        check_base_url_warnings("https://ollama.com", EndpointKind::OpenAICompatible).is_none()
    );
    assert!(
        check_base_url_warnings("https://ollama.com/api", EndpointKind::OllamaNative).is_none()
    );
    assert!(
        check_base_url_warnings("http://localhost:11434", EndpointKind::OpenAICompatible).is_none()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_ollama_native_endpoint_success() {
    // Clear Forbidden policy so Ollama Cloud native path is allowed.
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/api/chat")
            .json_body_includes(r#"{"model":"test-model"}"#);
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "message": {
                    "content": "Ollama native response"
                }
            }));
    });

    // Use a base URL ending in /api to trigger native mode
    let native_url = format!("{}/api", server.base_url().trim_end_matches('/'));
    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&native_url);
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_url: None,
        ollama_cloud_url: Some(native_url),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..test_config("http://127.0.0.1:1")
    };

    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(result, "Ollama native response");
}

#[test]
#[serial_test::serial(env)]
fn test_ollama_native_empty_content_reasoning() {
    // Isolate cloud keys so OpenRouter/Gemini cannot mask the reasoning-only Err.
    let _iso = isolate_cloud_env();

    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/api/chat");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "message": {
                    "content": "",
                    "thinking": "I am thinking deeply about this..."
                }
            }));
    });

    let native_url = format!("{}/api", server.base_url().trim_end_matches('/'));
    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&native_url);
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_url: None,
        ollama_cloud_url: Some(native_url),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..test_config("http://127.0.0.1:1")
    };

    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.contains("reasoning only"),
        "expected reasoning-only error, got: {err}"
    );
}

#[test]
#[serial_test::serial(env)]
fn test_api_dot_ollama_com_native_endpoint_success() {
    // Clear Forbidden policy so Ollama Cloud native path is allowed.
    let _iso = isolate_cloud_env();
    let server = MockServer::start();

    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/api/chat")
            .header("Authorization", "Bearer test-token")
            .json_body_includes(r#"{"model":"test-model"}"#);
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "message": {
                    "content": "api dot ollama native response"
                }
            }));
    });

    let base = format!("{}/api", server.base_url());
    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin = crate::test_support::provider_origins::register_ollama_cloud_builtin(&base);
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_url: None,
        ollama_cloud_url: Some(base),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..test_config("http://127.0.0.1:1")
    };

    let response = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(response, "api dot ollama native response");
    assert_eq!(mock.calls(), 1);
}

#[test]
#[serial_test::serial(env)]
fn test_openai_compatible_empty_content_reasoning() {
    // 0159: thinking-only must fail closed — never promote reasoning as content.
    let _iso = isolate_cloud_env();

    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [
                    {
                        "message": {
                            "content": "",
                            "reasoning": "internal chain"
                        }
                    }
                ]
            }));
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(
        result.is_err(),
        "expected reasoning-only Err, got: {:?}",
        result
    );
    let err = result.unwrap_err();
    assert!(
        err.contains("reasoning only"),
        "expected greppable reasoning only, got: {err}"
    );
}

#[test]
#[serial_test::serial(env)]
fn test_openai_compatible_reasoning_content_alias() {
    // reasoning_content alias still deserializes; pure CoT must not be promoted (0159).
    let _iso = isolate_cloud_env();

    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [
                    {
                        "message": {
                            "content": "",
                            "reasoning_content": "llama.cpp thinking chain here"
                        }
                    }
                ]
            }));
    });

    let config = test_config(&server.base_url());
    let result = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    );
    assert!(
        result.is_err(),
        "expected reasoning-only Err from reasoning_content alias, got: {:?}",
        result
    );
    let err = result.unwrap_err();
    assert!(
        err.contains("reasoning only"),
        "expected greppable reasoning only, got: {err}"
    );
}

#[test]
#[serial_test::serial(env)]
fn test_openai_compatible_content_think_tags_stripped() {
    let _iso = isolate_cloud_env();

    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [
                    {
                        "message": {
                            "content": "<think>scratch</think> Clean answer"
                        }
                    }
                ]
            }));
    });

    let config = test_config(&server.base_url());
    let response = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(response, "Clean answer");
}

#[test]
#[serial_test::serial(env)]
fn test_ollama_native_content_think_tags_stripped() {
    let _iso = isolate_cloud_env();

    let server = MockServer::start();

    server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/api/chat");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "message": {
                    "content": "<think>inner monologue</think> Ollama answer"
                }
            }));
    });

    let native_url = format!("{}/api", server.base_url().trim_end_matches('/'));
    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&native_url);
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_url: None,
        ollama_cloud_url: Some(native_url),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..test_config("http://127.0.0.1:1")
    };

    let response = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(response, "Ollama answer");
}

#[test]
fn test_ollama_key_alias_in_config() {
    // Verify that 'ollama_key' serde alias works for LocalModelConfig
    let toml_str = r#"
    base_url = ""
    ollama_key = "test-key-value"
    ollama_cloud_model = "minimax-m3:cloud"
    "#;
    let config: LocalModelConfig = toml::from_str(toml_str).unwrap();
    assert_eq!(
        config.ollama_cloud_api_key.as_deref(),
        Some("test-key-value")
    );
}

/// U17.1: an accept-then-hang server (TCP accepts but never sends headers)
/// must fail fast via the first-byte timeout, not wait for the full read
/// timeout.
#[test]
#[serial_test::serial(env)]
fn complete_first_byte_timeout_accept_then_hang() {
    use std::time::Instant;

    let _iso = isolate_cloud_env();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("get local addr");
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    std::thread::spawn(move || {
        // Accept connections and hold them open without reading/writing,
        // simulating an overloaded or hung model server.
        if let Ok((stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            // Hold until the test drops `release_tx` (or 15s safety). A wait
            // equal to the first-byte deadline races Linux RST vs timeout.
            let _ = release_rx.recv_timeout(Duration::from_secs(15));
            drop(stream);
        }
    });

    // Give the listener thread a moment to start accepting.
    std::thread::sleep(Duration::from_millis(100));

    let mut config = test_config(&format!("http://{}", addr));
    // Keep the inner ureq read timeout short so the spawned worker thread
    // finishes quickly after the first-byte timeout fires.
    config.timeout_secs = 5;

    let start = Instant::now();
    let result = complete_with_first_byte_timeout(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(3),
        Some(2),
    );
    let elapsed = start.elapsed();

    assert!(
        result.is_err(),
        "expected first-byte timeout error, got: {result:?}"
    );
    let err = result.unwrap_err();
    assert!(
        is_first_byte_timeout_error(&err),
        "expected first-byte timeout error, got: {err}"
    );
    // Under load CI may add ~1s; still well under the 5s read timeout.
    assert!(
        elapsed < Duration::from_secs(5),
        "expected <5s first-byte fail-fast, got {elapsed:?}"
    );
    drop(release_tx);
}

/// U17.2: connection-refused must fail fast without waiting for the first
/// byte or the read timeout.
#[test]
#[serial_test::serial(env)]
fn complete_first_byte_timeout_connection_refused() {
    use std::time::Instant;

    // Isolate cloud keys so fallback cannot mask the local refused path.
    let _iso = isolate_cloud_env();

    let config = test_config(&refused_local_url());
    let start = Instant::now();
    let result = complete_with_first_byte_timeout(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        None,
        Some(2),
    );
    let elapsed = start.elapsed();

    assert!(
        result.is_err(),
        "expected unreachable error, got: {result:?}"
    );
    let err = result.unwrap_err();
    assert!(
        err.contains("is unreachable"),
        "expected 'is unreachable' in error, got: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "expected fast fail <5s, got {elapsed:?}"
    );
}

#[test]
fn is_first_byte_timeout_error_classifies() {
    assert!(is_first_byte_timeout_error(
        "First byte timeout: model did not begin responding within 2s"
    ));
    assert!(!is_first_byte_timeout_error("Some other transport error"));
    assert!(!is_first_byte_timeout_error(""));
}

// --- Track 0073: CloudPolicy Forbidden network-assertion matrix ---

use crate::local_model::cloud_policy::{
    CLOUD_POLICY_ENV, CLOUD_POLICY_FORBIDDEN_CODE, CLOUD_POLICY_FORBIDDEN_VALUE,
    MCP_ALLOW_CLOUD_EGRESS_ENV,
};

/// Isolate process env + chdir so repo `.env` / ambient keys cannot enable cloud.
fn forbidden_cloud_isolation() -> Vec<TempEnv> {
    // Legitimate: chdir to OS temp so tests ignore the repo's real .env.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        let _ = std::env::set_current_dir(tmp);
    }
    vec![
        TempEnv::set(CLOUD_POLICY_ENV, CLOUD_POLICY_FORBIDDEN_VALUE),
        TempEnv::remove(MCP_ALLOW_CLOUD_EGRESS_ENV),
        TempEnv::set("GEMINI_API_KEY", "test-gemini-key-not-real"),
        TempEnv::set("OPENROUTER_API_KEY", "sk-or-v1-test-not-real"),
        TempEnv::remove("OPENROUTER_BASE_URL"),
    ]
}

#[test]
#[serial_test::serial(env)]
fn has_cloud_fallback_false_under_forbidden_even_with_keys() {
    let _guards = forbidden_cloud_isolation();
    let mut config = LocalModelConfig {
        base_url: "http://127.0.0.1:1".to_string(),
        ollama_cloud_url: Some("https://api.ollama.com".to_string()),
        ollama_cloud_api_key: Some("ollama-key".to_string()),
        ollama_cloud_model: Some("model:cloud".to_string()),
        ..LocalModelConfig::default()
    };
    config.generation_model = "test".to_string();
    assert!(
        has_cloud_fallback_credentials(&config),
        "credentials must be visible so the test is meaningful"
    );
    assert!(
        !has_cloud_fallback(&config),
        "has_cloud_fallback must ignore cloud under Forbidden"
    );
    // Local URL present → still configured; cloud-only would not be.
    assert!(is_configured(&config));
    config.base_url.clear();
    assert!(
        !is_configured(&config),
        "is_configured must ignore cloud keys under Forbidden"
    );
}

#[test]
#[serial_test::serial(env)]
fn complete_forbidden_zero_http_to_ollama_cloud_mock() {
    let cloud = MockServer::start();
    let mock = cloud.mock(|when, then| {
        when.any_request();
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "should never see this" } }]
            }));
    });

    let _guards = forbidden_cloud_isolation();
    let config = LocalModelConfig {
        base_url: "http://127.0.0.1:1".to_string(),
        generation_model: "test-model".to_string(),
        timeout_secs: 5,
        ollama_cloud_url: Some(cloud.base_url()),
        ollama_cloud_api_key: Some("ollama-key".to_string()),
        ollama_cloud_model: Some("model:cloud".to_string()),
        ..LocalModelConfig::default()
    };

    let err = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(3),
    )
    .expect_err("Forbidden + local-down must error without cloud");
    assert!(
        err.contains(CLOUD_POLICY_FORBIDDEN_CODE),
        "error must name cloud_policy_forbidden, got: {err}"
    );
    assert!(
        err.contains(MCP_ALLOW_CLOUD_EGRESS_ENV),
        "error must name opt-in env, got: {err}"
    );
    mock.assert_calls(0);
}

/// F-002: compose MCP spawn-env helper + complete under the inherited
/// Forbidden marker (keystone path without spawning a real binary).
#[test]
#[serial_test::serial(env)]
fn mcp_spawn_env_inherited_forbidden_zero_http_to_cloud_mock() {
    use crate::local_model::cloud_policy::{
        CLOUD_POLICY_ENV, MCP_ALLOW_CLOUD_EGRESS_ENV, mcp_tool_spawn_env,
    };

    let cloud = MockServer::start();
    let mock = cloud.mock(|when, then| {
        when.any_request();
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "should never see this" } }]
            }));
    });

    // Parent MCP host: no allow-cloud opt-in → spawn env includes Forbidden.
    let _allow = TempEnv::remove(MCP_ALLOW_CLOUD_EGRESS_ENV);
    let spawn_env = mcp_tool_spawn_env();
    assert!(
        spawn_env
            .iter()
            .any(|(k, v)| k == CLOUD_POLICY_ENV && v == "forbidden"),
        "MCP spawn must set Forbidden marker"
    );
    assert!(
        spawn_env
            .iter()
            .any(|(k, v)| k == "LEDGERFUL_NON_INTERACTIVE" && v == "1")
    );

    // Child inherits spawn env (apply the same pairs the parent would set).
    let mut env_guards: Vec<TempEnv> = Vec::new();
    env_guards.push(TempEnv::remove("OPENROUTER_API_KEY"));
    env_guards.push(TempEnv::remove("GEMINI_API_KEY"));
    // Legitimate: chdir to OS temp so repo .env is ignored.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        let _ = std::env::set_current_dir(tmp);
    }
    for (k, v) in &spawn_env {
        env_guards.push(TempEnv::set(k, v));
    }
    assert!(CloudPolicy::from_env().is_forbidden());

    let config = LocalModelConfig {
        base_url: "http://127.0.0.1:1".to_string(),
        generation_model: "test-model".to_string(),
        timeout_secs: 5,
        ollama_cloud_url: Some(cloud.base_url()),
        ollama_cloud_api_key: Some("ollama-key".to_string()),
        ollama_cloud_model: Some("model:cloud".to_string()),
        ..LocalModelConfig::default()
    };

    let err = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(3),
    )
    .expect_err("MCP-inherited Forbidden + local-down must not hit cloud");
    assert!(
        err.contains(CLOUD_POLICY_FORBIDDEN_CODE),
        "error must name cloud_policy_forbidden, got: {err}"
    );
    assert!(
        err.contains(MCP_ALLOW_CLOUD_EGRESS_ENV),
        "error must name opt-in env, got: {err}"
    );
    mock.assert_calls(0);
    drop(env_guards);
}

#[test]
#[serial_test::serial(env)]
fn complete_forbidden_zero_http_to_openrouter_mock() {
    let cloud = MockServer::start();
    let mock = cloud.mock(|when, then| {
        when.any_request();
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "should never see this" } }]
            }));
    });

    let _guards = forbidden_cloud_isolation();
    // Point OPENROUTER_BASE_URL at the mock; Forbidden must still zero hits.
    let _or_url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
    let config = LocalModelConfig {
        base_url: "http://127.0.0.1:1".to_string(),
        generation_model: "test-model".to_string(),
        timeout_secs: 5,
        ..LocalModelConfig::default()
    };

    let err = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(3),
    )
    .expect_err("Forbidden + local-down must error without OpenRouter");
    assert!(err.contains(CLOUD_POLICY_FORBIDDEN_CODE), "got: {err}");
    assert!(err.contains(MCP_ALLOW_CLOUD_EGRESS_ENV), "got: {err}");
    mock.assert_calls(0);
}

#[test]
#[serial_test::serial(env)]
fn complete_forbidden_with_config_ollama_and_env_gemini_openrouter() {
    // Config-sourced Ollama Cloud + env-sourced Gemini/OpenRouter keys;
    // local closed; Forbidden → zero cloud HTTP + structured error.
    let cloud = MockServer::start();
    let mock = cloud.mock(|when, then| {
        when.any_request();
        then.status(200).body("nope");
    });

    let _guards = forbidden_cloud_isolation();
    let _or_url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_url: None,
        generation_model: "test-model".to_string(),
        timeout_secs: 5,
        ollama_cloud_url: Some(cloud.base_url()),
        ollama_cloud_api_key: Some("from-config".to_string()),
        ollama_cloud_model: Some("cloud-model".to_string()),
        ..LocalModelConfig::default()
    };

    let err = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(3),
    )
    .expect_err("must fail closed");
    assert!(err.contains(CLOUD_POLICY_FORBIDDEN_CODE), "got: {err}");
    mock.assert_calls(0);
}

/// 0073 Codex R1: priority chain listing cloud backends must resolve
/// Local-only under Forbidden, and complete must emit zero cloud HTTP.
#[test]
#[serial_test::serial(env)]
fn priority_chain_forbidden_zero_http_to_cloud_mock() {
    use crate::commands::ask::{Backend, resolve_provider_entries};
    use crate::config::model::{Config, Provider, ProviderEntry, ProvidersConfig};

    let cloud = MockServer::start();
    let mock = cloud.mock(|when, then| {
        when.any_request();
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "should never see this" } }]
            }));
    });

    let _guards = forbidden_cloud_isolation();
    let _or_url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
    let _or_key = TempEnv::set("OPENROUTER_API_KEY", "sk-or-v1-test-not-real");

    let mut config = Config::default();
    config.local_model.base_url = "http://127.0.0.1:1".to_string();
    config.local_model.generation_model = "test-model".to_string();
    config.local_model.timeout_secs = 5;
    config.local_model.ollama_cloud_url = Some(cloud.base_url());
    config.local_model.ollama_cloud_api_key = Some("ollama-key".to_string());
    config.local_model.ollama_cloud_model = Some("model:cloud".to_string());
    config.ask.providers = ProvidersConfig {
        priority: vec![
            ProviderEntry {
                backend: Provider::OpenRouter,
                model: Some("or-model".to_string()),
                timeout_secs: Some(5),
                api_key_env: Some("OPENROUTER_API_KEY".to_string()),
                base_url: Some(cloud.base_url()),
            },
            ProviderEntry {
                backend: Provider::OllamaCloud,
                model: Some("model:cloud".to_string()),
                timeout_secs: Some(5),
                api_key_env: None,
                base_url: Some(cloud.base_url()),
            },
            ProviderEntry {
                backend: Provider::Gemini,
                model: None,
                timeout_secs: Some(5),
                api_key_env: None,
                base_url: None,
            },
            ProviderEntry {
                backend: Provider::Local,
                model: Some("test-model".to_string()),
                timeout_secs: Some(5),
                api_key_env: None,
                base_url: Some("http://127.0.0.1:1".to_string()),
            },
        ],
    };

    let entries =
        resolve_provider_entries(&config, Some(Backend::Local)).expect("resolve must succeed");
    assert!(
        entries.iter().all(|e| e.backend == Provider::Local),
        "Forbidden priority chain must be pure Local-only, got: {entries:?}"
    );
    assert!(!entries.is_empty());

    // complete path that would be used after priority truncation
    let err = complete(
        &config.local_model,
        &test_messages(),
        &CompletionOptions::default(),
        Some(3),
    )
    .expect_err("Forbidden + local-down must not hit cloud via priority chain");
    assert!(
        err.contains(CLOUD_POLICY_FORBIDDEN_CODE),
        "error must name cloud_policy_forbidden, got: {err}"
    );
    assert!(
        err.contains(MCP_ALLOW_CLOUD_EGRESS_ENV),
        "error must name opt-in env, got: {err}"
    );
    mock.assert_calls(0);
}

#[test]
#[serial_test::serial(env)]
fn gemini_complete_blocked_under_forbidden() {
    let _guards = forbidden_cloud_isolation();
    let gemini = crate::config::model::GeminiConfig {
        api_key: Some("fake".to_string()),
        ..Default::default()
    };
    let err = gemini_complete(&gemini, &test_messages(), &CompletionOptions::default())
        .expect_err("gemini_complete must hard-fail under Forbidden");
    assert!(err.contains(CLOUD_POLICY_FORBIDDEN_CODE), "got: {err}");
    assert!(err.contains(MCP_ALLOW_CLOUD_EGRESS_ENV), "got: {err}");
}

#[test]
#[serial_test::serial(env)]
fn openrouter_sanitize_redacts_api_key_shaped_strings() {
    // Allowed policy: OpenRouter arm receives sanitized bodies.
    // A body_includes(secret) mock must see zero hits; the general mock gets the call.
    let server = MockServer::start();
    let secret = "AKIAIOSFODNN7EXAMPLE";
    // Register the leak detector first so it is evaluated when matching.
    let secret_leak_mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions")
            .body_includes(secret);
        then.status(500).body("secret leaked into request body");
    });
    let ok_mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "ok" } }]
            }));
    });

    let _pol = TempEnv::remove(CLOUD_POLICY_ENV);
    let _key = TempEnv::set(
        "LEDGERFUL_OPENROUTER_ENDPOINT_KEY",
        "sk-or-v1-test-key-not-real",
    );
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &server.base_url());
    // Legitimate: chdir to OS temp so repo .env is ignored.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        let _ = std::env::set_current_dir(tmp);
    }

    let config = LocalModelConfig {
        base_url: String::new(),
        generation_model: "test".to_string(),
        timeout_secs: 10,
        ..LocalModelConfig::default()
    };
    let messages = vec![ChatMessage {
        role: "user".to_string(),
        content: format!("api_key = \"{secret}\""),
    }];
    let result = complete(&config, &messages, &CompletionOptions::default(), Some(5));
    assert!(
        result.is_ok(),
        "OpenRouter mock should succeed under Allowed with sanitized body; got: {result:?}"
    );
    assert_eq!(
        secret_leak_mock.calls(),
        0,
        "OpenRouter request body must not contain the raw API-key-shaped secret"
    );
    assert!(
        ok_mock.calls() >= 1,
        "expected at least one sanitized OpenRouter call"
    );
}

// --- 0160 multi-cause cloud fallback honesty ---

/// 0747: local unreachable stops there; the thinking-only Ollama Cloud arm is
/// never asked and no cascade report appears.
#[test]
#[serial_test::serial(env)]
fn local_unreachable_never_reaches_a_cloud_arm() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    let cloud = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/api/chat");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "message": {
                    "content": "",
                    "thinking": "I am thinking deeply about the dogfood case..."
                }
            }));
    });

    let native_url = format!("{}/api", server.base_url().trim_end_matches('/'));
    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&native_url);
    let config = LocalModelConfig {
        base_url: "http://127.0.0.1:1".to_string(),
        generation_url: None,
        generation_model: "test-model".to_string(),
        timeout_secs: 10,
        ollama_cloud_url: Some(native_url),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..LocalModelConfig::default()
    };

    let err = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(5),
    )
    .expect_err("a failed local model is final");
    assert_eq!(cloud.calls(), 0, "cloud contacted: {err}");
    assert!(err.contains("unreachable"), "local cause named: {err}");
    assert!(
        err.contains(super::fallback_error::CLOUD_NOT_USED),
        "explanation: {err}"
    );
    assert!(!err.contains("Cloud fallback exhausted"), "{err}");
}

/// DoD-3 / M1: cloud-only OC reasoning-only — no false local claim.
#[test]
#[serial_test::serial(env)]
fn multi_cause_cloud_only_reasoning_only_no_false_local() {
    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{
                    "message": {
                        "content": "",
                        "reasoning": "cloud-only chain of thought"
                    }
                }]
            }));
    });

    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&server.base_url());
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_url: None,
        generation_model: "test-model".to_string(),
        timeout_secs: 10,
        ollama_cloud_url: Some(server.base_url()),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..LocalModelConfig::default()
    };

    let err = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(5),
    )
    .expect_err("expected cloud-only CQ fail");
    assert!(err.contains("Cloud fallback exhausted"), "M2: {err}");
    assert!(
        !err.contains("after local attempt"),
        "M1 no after local attempt: {err}"
    );
    assert!(
        !err.lines().any(|l| l.trim().starts_with("Local:")),
        "M1 no Local: section: {err}"
    );
    assert!(err.contains("reasoning only"), "reasoning only: {err}");
}

/// M4: hard-deadline sizing includes cloud arms; cascade report not erased.
/// 0747: with a local server to ask, no cloud arm is counted.
#[test]
#[serial_test::serial(env)]
fn hard_deadline_sizing_and_multi_cause_not_opaque_only() {
    let _iso = isolate_cloud_env();
    let dir = tempfile::tempdir().expect("hermetic cwd");
    let _cwd = crate::tests::DirGuard::new(dir.path());
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .delay(Duration::from_millis(400))
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{
                    "message": {
                        "content": "",
                        "reasoning": "delayed reasoning only"
                    }
                }]
            }));
    });

    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&server.base_url());
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_model: "test-model".to_string(),
        timeout_secs: 30,
        ollama_cloud_url: Some(server.base_url()),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..LocalModelConfig::default()
    };

    let mut with_local = config.clone();
    with_local.base_url = "http://127.0.0.1:1".to_string();
    assert_eq!(
        hard_deadline_secs(&with_local, Some(3)),
        3 + HARD_DEADLINE_BUFFER_SECS
    );

    // Explicit short CLI timeout: primary=3, cloud=3, arms=1 → deadline = 3+3+5 = 11.
    let override_secs = Some(3u64);
    let deadline = hard_deadline_secs(&config, override_secs);
    assert!(
        deadline >= 3 + 3 + HARD_DEADLINE_BUFFER_SECS,
        "M4 formula primary + arms*cloud + buffer, got {deadline}"
    );
    // Without cloud, would be primary+5 only.
    let mut no_cloud = config.clone();
    no_cloud.ollama_cloud_url = None;
    no_cloud.ollama_cloud_api_key = None;
    no_cloud.ollama_cloud_model = None;
    assert_eq!(
        hard_deadline_secs(&no_cloud, override_secs),
        3 + HARD_DEADLINE_BUFFER_SECS
    );

    let err = complete_with_hard_deadline(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        override_secs,
    )
    .expect_err("expected multi-cause or cascade error");
    // Must not be opaque hard-timeout-only when cascade can produce a report.
    let is_hard_only = err.starts_with("Hard timeout:")
        && !err.contains("cascade")
        && !err.contains("reasoning only");
    assert!(
        !is_hard_only,
        "M4 must not erase to opaque hard-timeout-only, got: {err}"
    );
    assert!(
        err.contains("Cloud fallback exhausted") || err.contains("reasoning only"),
        "expected multi-cause or CQ tokens, got: {err}"
    );
}

#[test]
#[serial_test::serial(env)]
fn hard_deadline_message_mentions_cascade_when_cloud_possible() {
    // Pure formula unit (no HTTP): with credentials, deadline expands.
    let _iso = isolate_cloud_env();
    let dir = tempfile::tempdir().expect("hermetic cwd");
    let _cwd = crate::tests::DirGuard::new(dir.path());
    let config = LocalModelConfig {
        base_url: String::new(),
        ollama_cloud_url: Some("https://example.invalid".to_string()),
        ollama_cloud_api_key: Some("k".to_string()),
        ollama_cloud_model: Some("m".to_string()),
        timeout_secs: 10,
        ..LocalModelConfig::default()
    };
    assert_eq!(configured_cloud_arm_count(&config), 1);
    // arms=1 → primary + 1*cloud + buffer
    assert_eq!(
        hard_deadline_secs(&config, Some(10)),
        10 + 10 + HARD_DEADLINE_BUFFER_SECS
    );
    assert_eq!(
        hard_deadline_secs(&config, None),
        10 + DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS + HARD_DEADLINE_BUFFER_SECS
    );
}

/// B4: content-quality on OC short-circuits — OR mock must not be hit.
#[test]
#[serial_test::serial(env)]
fn content_quality_short_circuits_further_cloud_arms() {
    use env_guard::TempEnv;

    let oc = MockServer::start();
    oc.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{
                    "message": {
                        "content": "",
                        "reasoning": "stop here"
                    }
                }]
            }));
    });
    let or = MockServer::start();
    let or_mock = or.mock(|when, then| {
        when.any_request();
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "should not be called" } }]
            }));
    });

    let _gem = TempEnv::remove("GEMINI_API_KEY");
    let _pol = TempEnv::remove(crate::local_model::cloud_policy::CLOUD_POLICY_ENV);
    let _or = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _orm = TempEnv::set("OPENROUTER_MODEL", "test/model");
    let _orb = TempEnv::set("OPENROUTER_BASE_URL", &or.base_url());
    // Isolate repo .env (Gemini keys etc.) without leaking process cwd.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let _cwd = if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        Some(crate::tests::DirGuard::new(&tmp))
    } else {
        None
    };

    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&oc.base_url());
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_model: "test-model".to_string(),
        timeout_secs: 10,
        ollama_cloud_url: Some(oc.base_url()),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..LocalModelConfig::default()
    };

    let err = complete(
        &config,
        &test_messages(),
        &CompletionOptions::default(),
        Some(5),
    )
    .expect_err("CQ exhaust");
    assert!(err.contains("reasoning only") || err.contains("content-quality"));
    assert_eq!(
        or_mock.calls(),
        0,
        "B4: OpenRouter must not be called after OC content-quality"
    );
}

/// Codex P2: Forbidden policy + credentials must not expand hard-deadline for
/// nonexistent cloud arms (has_cloud_fallback, not credentials alone).
#[test]
#[serial_test::serial(env)]
fn hard_deadline_forbidden_policy_does_not_expand_for_creds() {
    use env_guard::TempEnv;
    let _iso = isolate_cloud_env();
    let _pol = TempEnv::set(
        crate::local_model::cloud_policy::CLOUD_POLICY_ENV,
        "forbidden",
    );
    let config = LocalModelConfig {
        base_url: "http://127.0.0.1:1".to_string(),
        ollama_cloud_url: Some("https://example.invalid".to_string()),
        ollama_cloud_api_key: Some("k".to_string()),
        ollama_cloud_model: Some("m".to_string()),
        timeout_secs: 10,
        ..LocalModelConfig::default()
    };
    assert!(
        has_cloud_fallback_credentials(&config),
        "creds present for fixture"
    );
    assert!(
        !has_cloud_fallback(&config),
        "Forbidden must deny cloud fallback"
    );
    assert_eq!(
        hard_deadline_secs(&config, Some(10)),
        10 + HARD_DEADLINE_BUFFER_SECS,
        "must not expand for cloud arms when policy forbids cascade"
    );
}

// --- 0747: a failed local model never reaches the cloud ---

/// Run every completion entry point against `local_url` with OpenRouter
/// configured, and return the explanations. The cloud must see nothing.
/// The address is made after the cloud listens: a port that was only just
/// freed could be given to the cloud.
fn failures_that_stay_local(local_url: impl FnOnce() -> String) -> Vec<String> {
    let cloud = MockServer::start();
    let local_url = &local_url();
    let requests = cloud.mock(|when, then| {
        when.any_request();
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "from the cloud" } }]
            }));
    });
    let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
    let mut config = test_config(local_url);
    config.timeout_secs = 5;
    let options = CompletionOptions::default();
    assert!(has_cloud_fallback(&config), "fixture: cloud configured");
    assert_eq!(
        hard_deadline_secs(&config, Some(5)),
        5 + HARD_DEADLINE_BUFFER_SECS
    );

    let errors = vec![
        complete(&config, &test_messages(), &options, Some(5)).expect_err("complete"),
        complete_with_hard_deadline(&config, &test_messages(), &options, Some(5))
            .expect_err("hard deadline"),
        complete_with_first_byte_timeout(&config, &test_messages(), &options, Some(5), Some(5))
            .expect_err("first byte"),
    ];
    assert_eq!(requests.calls(), 0, "cloud contacted: {errors:?}");
    let origin = crate::local_model::egress::shown_origin(local_url);
    for error in &errors {
        assert!(error.contains(&origin), "local server named: {error}");
        assert!(
            error.contains(super::fallback_error::CLOUD_NOT_USED),
            "{error}"
        );
        assert!(
            error.contains("ledgerful config models --answers cloud --provider openrouter"),
            "{error}"
        );
        assert!(
            error.contains("ledgerful ask --backend open-router"),
            "{error}"
        );
    }
    errors
}

#[test]
#[serial_test::serial(env)]
fn refused_connection_sends_nothing_to_the_cloud() {
    let _iso = isolate_cloud_env();
    let errors = failures_that_stay_local(refused_local_url);
    for error in &errors {
        assert!(error.contains("unreachable"), "{error}");
    }
}

#[test]
#[serial_test::serial(env)]
fn local_http_500_sends_nothing_to_the_cloud() {
    let _iso = isolate_cloud_env();
    let local = MockServer::start();
    let requests = local.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(500).body("boom");
    });
    let errors = failures_that_stay_local(|| local.base_url());
    assert_eq!(requests.calls(), 3);
    for error in &errors {
        assert!(error.contains("returned 500"), "{error}");
        assert_eq!(
            super::fallback_error::classify_error(error),
            super::fallback_error::ErrorClass::Other,
            "{error}"
        );
    }
}

#[test]
#[serial_test::serial(env)]
fn refused_local_origin_sends_nothing_to_the_cloud() {
    let _iso = isolate_cloud_env();
    failures_that_stay_local(|| "http://192.0.2.10:9000".to_string());
}

/// A cloud `--backend` and a machine set to cloud still reach the cloud, and
/// neither asks the local server.
#[test]
#[serial_test::serial(env)]
fn a_chosen_cloud_is_reached_without_asking_the_local_server() {
    use crate::config::model::Provider;
    use crate::local_model::egress;

    let _iso = isolate_cloud_env();
    let local = MockServer::start();
    let local_requests = local.mock(|when, then| {
        when.any_request();
        then.status(500);
    });
    let cloud = MockServer::start();
    let requests = cloud.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "from the cloud" } }]
            }));
    });
    let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
    let config = test_config(&local.base_url());
    let run = || {
        complete(
            &config,
            &test_messages(),
            &CompletionOptions::default(),
            Some(5),
        )
    };

    {
        let _explicit = egress::allow_explicit_cloud(Provider::OpenRouter);
        assert_eq!(run().as_deref(), Ok("from the cloud"));
    }
    egress::publish_host_config(
        egress::begin_host_config_load(),
        std::iter::empty(),
        Some(crate::config::machine::AnswersMode::Cloud {
            provider: Provider::OpenRouter,
            model: None,
        }),
    );
    let chosen = run();
    egress::clear_host_config_origins();
    assert_eq!(chosen.as_deref(), Ok("from the cloud"));
    assert_eq!(requests.calls(), 2);
    assert_eq!(local_requests.calls(), 0);
}

/// A named provider without a key is an error: neither the local model nor
/// another provider answers in its place.
#[test]
#[serial_test::serial(env)]
fn a_named_cloud_without_a_key_asks_nobody() {
    use crate::config::model::Provider;
    use crate::local_model::egress;

    let _iso = isolate_cloud_env();
    let other = MockServer::start();
    let requests = other.mock(|when, then| {
        when.any_request();
        then.status(500);
    });
    let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &other.base_url());
    let _explicit = egress::allow_explicit_cloud(Provider::OllamaCloud);
    for local in [other.base_url(), String::new()] {
        let error = complete(
            &test_config(&local),
            &test_messages(),
            &CompletionOptions::default(),
            Some(5),
        )
        .expect_err("no key for the named provider");
        assert!(error.contains("OLLAMA_CLOUD_API_KEY"), "{error}");
    }
    assert_eq!(requests.calls(), 0);
}

// --- 0534 ReviewPatch egress sanitize (cloud arms) ---

const REVIEW_PATCH_AWS_SECRET: &str = "AKIAIOSFODNN7EXAMPLE";
const REVIEW_PATCH_GENERIC_SECRET: &str = "abcdef1234567890abcdef1234567890";

/// Messages shaped like the real ReviewPatch Ask path: `build_ask_user_prompt`
/// (non-global, dirty tree, `ReviewPatch`, diff present) then `assemble_context`.
/// `is_global: true` or a clean tree would drop the diff and make leak checks vacuous.
fn review_patch_messages() -> Vec<ChatMessage> {
    let diff = format!(
        "diff --git a/cfg.toml b/cfg.toml\n+api_key = \"{REVIEW_PATCH_AWS_SECRET}\"\n+endpoint = \"https://x.example/v1?token={REVIEW_PATCH_GENERIC_SECRET}\"\n"
    );
    let packet = crate::impact::packet::ImpactPacket::default();
    let user_prompt = crate::commands::ask::build_ask_user_prompt(
        "review this patch",
        false,
        false,
        &packet,
        false,
        crate::gemini::modes::GeminiMode::ReviewPatch,
        Some(&diff),
    );
    assert!(
        user_prompt.contains(REVIEW_PATCH_AWS_SECRET)
            && user_prompt.contains(REVIEW_PATCH_GENERIC_SECRET),
        "fixture must carry both secrets into the ReviewPatch prompt: {user_prompt}"
    );
    crate::local_model::context::assemble_context(
        "You are Ledgerful.",
        &user_prompt,
        &[],
        32_768,
        crate::local_model::context::AdaptiveMode::ChangesFocus,
    )
}

#[test]
#[serial_test::serial(env)]
fn review_patch_egress_ollama_cloud_redacts_diff_secrets() {
    let _iso = isolate_cloud_env();
    let dir = tempfile::tempdir().expect("hermetic cwd");
    let _cwd = crate::tests::DirGuard::new(dir.path());
    let server = MockServer::start();
    let aws_leak = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/api/chat")
            .body_includes(REVIEW_PATCH_AWS_SECRET);
        then.status(500).body("aws secret leaked");
    });
    let generic_leak = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/api/chat")
            .body_includes(REVIEW_PATCH_GENERIC_SECRET);
        then.status(500).body("generic secret leaked");
    });
    let ok = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/api/chat")
            .body_includes("[REDACTED");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({ "message": { "content": "ok" } }));
    });

    // `detect_endpoint_kind` only selects native /api/chat for a URL ending `/api`.
    let native_url = format!("{}/api", server.base_url().trim_end_matches('/'));
    // 0614 D1: the mock stands in for the Ollama Cloud built-in origin.
    let _oc_origin =
        crate::test_support::provider_origins::register_ollama_cloud_builtin(&native_url);
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_url: None,
        generation_model: "test".to_string(),
        timeout_secs: 10,
        ollama_cloud_url: Some(native_url),
        ollama_cloud_api_key: Some("test-token".to_string()),
        ollama_cloud_model: Some("test-model".to_string()),
        ..LocalModelConfig::default()
    };
    let result = complete_with_hard_deadline(
        &config,
        &review_patch_messages(),
        &CompletionOptions::default(),
        Some(5),
    );
    assert!(result.is_ok(), "Ollama Cloud mock must succeed: {result:?}");
    assert_eq!(
        aws_leak.calls(),
        0,
        "AWS-shaped secret reached Ollama Cloud"
    );
    assert_eq!(
        generic_leak.calls(),
        0,
        "generic token= secret reached Ollama Cloud"
    );
    assert!(ok.calls() >= 1, "expected a redacted Ollama Cloud request");
}

#[test]
#[serial_test::serial(env)]
fn review_patch_egress_openrouter_redacts_diff_secrets() {
    let _iso = isolate_cloud_env();
    let dir = tempfile::tempdir().expect("hermetic cwd");
    let _cwd = crate::tests::DirGuard::new(dir.path());
    let server = MockServer::start();
    let aws_leak = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions")
            .body_includes(REVIEW_PATCH_AWS_SECRET);
        then.status(500).body("aws secret leaked");
    });
    let generic_leak = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions")
            .body_includes(REVIEW_PATCH_GENERIC_SECRET);
        then.status(500).body("generic secret leaked");
    });
    let ok = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions")
            .body_includes("[REDACTED");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "ok" } }]
            }));
    });

    let _key = TempEnv::set(
        "LEDGERFUL_OPENROUTER_ENDPOINT_KEY",
        "sk-or-v1-test-key-not-real",
    );
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &server.base_url());
    let config = LocalModelConfig {
        base_url: String::new(),
        generation_model: "test".to_string(),
        timeout_secs: 10,
        ..LocalModelConfig::default()
    };
    let result = complete_with_hard_deadline(
        &config,
        &review_patch_messages(),
        &CompletionOptions::default(),
        Some(5),
    );
    assert!(result.is_ok(), "OpenRouter mock must succeed: {result:?}");
    assert_eq!(aws_leak.calls(), 0, "AWS-shaped secret reached OpenRouter");
    assert_eq!(
        generic_leak.calls(),
        0,
        "generic token= secret reached OpenRouter"
    );
    assert!(ok.calls() >= 1, "expected a redacted OpenRouter request");
}

/// Control: the Local arm is raw by design (local-first; RT-A1 covers cloud arms).
#[test]
#[serial_test::serial(env)]
fn review_patch_egress_local_arm_stays_raw_by_design() {
    let _iso = isolate_cloud_env();
    let dir = tempfile::tempdir().expect("hermetic cwd");
    let _cwd = crate::tests::DirGuard::new(dir.path());
    let server = MockServer::start();
    let raw = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions")
            .body_includes(REVIEW_PATCH_AWS_SECRET);
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": "ok" } }]
            }));
    });
    let config = LocalModelConfig {
        base_url: server.base_url(),
        generation_model: "test".to_string(),
        timeout_secs: 10,
        ..LocalModelConfig::default()
    };
    let result = complete_with_hard_deadline(
        &config,
        &review_patch_messages(),
        &CompletionOptions::default(),
        Some(5),
    );
    assert!(result.is_ok(), "Local mock must succeed: {result:?}");
    assert_eq!(
        raw.calls(),
        1,
        "Local arm is expected to receive the raw diff"
    );
}

/// Structural pin: Ask's non-Gemini arms reach cloud only through the
/// sanitizing completion choke point, and sanitize precedes the cloud arms.
#[test]
#[serial_test::serial(env)]
fn review_patch_egress_choke_point_is_structurally_pinned() {
    fn body_of<'a>(src: &'a str, sig: &str) -> &'a str {
        let start = src.find(sig).unwrap_or_else(|| panic!("missing {sig}"));
        let rest = &src[start..];
        let tail = &rest[sig.len()..];
        let end = ["\nfn ", "\npub(crate) fn ", "\npub fn "]
            .iter()
            .filter_map(|m| tail.find(m))
            .min()
            .map_or(rest.len(), |i| i + sig.len());
        &rest[..end]
    }
    let legacy = include_str!("../../commands/ask/legacy_complete.rs");
    let render = include_str!("../../commands/ask/render.rs");
    let complete = include_str!("complete.rs");

    let legacy_body = body_of(legacy, "pub(crate) fn execute_legacy_complete(");
    let providers_body = body_of(render, "pub(crate) fn execute_ask_with_providers(");
    for (name, body) in [("legacy", legacy_body), ("providers", providers_body)] {
        assert!(
            body.contains("complete_with_hard_deadline("),
            "{name} path must reach cloud via complete_with_hard_deadline"
        );
        for banned in [
            "ureq::",
            "complete_with_endpoint(",
            "gemini_complete_unsanitized(",
        ] {
            assert!(
                !body.contains(banned),
                "{name} path must not call {banned} directly"
            );
        }
    }

    let opts = body_of(complete, "fn complete_with_options(");
    let sanitize = opts
        .find("sanitize_messages_for_egress(messages)")
        .expect("complete_with_options must sanitize messages");
    // 0614 D1: Ollama Cloud and OpenRouter share one arm loop driven by
    // `resolve_cloud_arm_with`; Gemini resolves after it.
    let ollama = opts
        .find("(Provider::OllamaCloud, \"Ollama Cloud fallback\")")
        .expect("ollama cloud arm");
    let openrouter = opts
        .find("(Provider::OpenRouter, \"OpenRouter fallback\")")
        .expect("openrouter arm");
    let gemini = opts
        .find("resolve_cloud_arm_with(Provider::Gemini")
        .expect("gemini arm");
    assert!(sanitize < ollama && sanitize < openrouter && sanitize < gemini);
    // The Local arm's earlier complete_with_endpoint is expected; every call after
    // the sanitize must take the sanitized copy.
    let cloud_part = &opts[sanitize..];
    assert!(
        cloud_part.matches("&sanitized_messages").count() >= 2,
        "the Ollama Cloud / OpenRouter arm loop and Gemini fallback must take the sanitized copy"
    );
    assert!(
        !cloud_part.contains("&messages,"),
        "no cloud arm may take the raw messages after the sanitize"
    );
}

// ---------------------------------------------------------------------------
// 0614 PR-1 (D2): LEDGERFUL_NO_NETWORK is authoritative for model network.
// Every network assertion counts accepted TCP connections on a loopback
// ConnProbe. Built-in Gemini/OpenRouter origins are pinned to a loopback sink
// via TestProviderOrigins so no test can reach a real provider.
// ---------------------------------------------------------------------------

mod no_network_d2 {
    use super::*;
    use crate::test_support::conn_probe::ConnProbe;
    use crate::test_support::provider_origins::TestProviderOrigins;
    use crate::util::network::NO_NETWORK_ENV;

    const NO_NETWORK_FORBIDDEN: &str =
        "cloud_policy_forbidden: Model network access is disabled by LEDGERFUL_NO_NETWORK.";
    const NO_NETWORK_MSG: &str = "Model network access is disabled by LEDGERFUL_NO_NETWORK.";

    /// Built-in provider origins → `sink` (never the internet).
    fn loopback_builtins(sink: &ConnProbe) -> TestProviderOrigins {
        TestProviderOrigins::new()
            .gemini(&format!("{}/v1beta/models", sink.url()))
            .openrouter(&format!("{}/api/v1", sink.url()))
    }

    fn cloud_only_config() -> LocalModelConfig {
        test_config("")
    }

    fn ollama_cloud_config(url: &str) -> LocalModelConfig {
        let mut config = cloud_only_config();
        config.ollama_cloud_url = Some(url.to_string());
        config.ollama_cloud_api_key = Some("test-ollama-key-not-real".to_string());
        config.ollama_cloud_model = Some("model:cloud".to_string());
        config
    }

    fn run_complete(config: &LocalModelConfig) -> Result<String, String> {
        complete(
            config,
            &test_messages(),
            &CompletionOptions::default(),
            Some(5),
        )
    }

    /// DoD-3 (RED): the Ollama Cloud arm opens no connection under the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_blocks_ollama_cloud_arm() {
        let _iso = isolate_cloud_env();
        let sink = ConnProbe::serve_model();
        let _origins = loopback_builtins(&sink);
        let cloud = ConnProbe::serve_model();
        let config = ollama_cloud_config(&cloud.url());
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");

        let result = run_complete(&config);
        assert_eq!(
            cloud.accepts(),
            0,
            "Ollama Cloud arm connected under LEDGERFUL_NO_NETWORK: {result:?}"
        );
        assert_eq!(sink.accepts(), 0, "built-in origin connected: {result:?}");
        assert_eq!(result, Err(NO_NETWORK_FORBIDDEN.to_string()));
    }

    /// DoD-3 (RED): the OpenRouter arm opens no connection under the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_blocks_openrouter_arm() {
        let _iso = isolate_cloud_env();
        let sink = ConnProbe::serve_model();
        let _origins = loopback_builtins(&sink);
        let cloud = ConnProbe::serve_model();
        let _key = TempEnv::set("OPENROUTER_API_KEY", "sk-or-test-not-real");
        let _base = TempEnv::set("OPENROUTER_BASE_URL", &cloud.url());
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");

        let result = run_complete(&cloud_only_config());
        assert_eq!(
            cloud.accepts(),
            0,
            "OpenRouter arm connected under LEDGERFUL_NO_NETWORK: {result:?}"
        );
        assert_eq!(sink.accepts(), 0, "built-in origin connected: {result:?}");
        assert_eq!(result, Err(NO_NETWORK_FORBIDDEN.to_string()));
    }

    /// DoD-3 (CONTROL): with the flag unset the OpenRouter arm is reached.
    /// 0614 D1: a loopback gateway gets the dedicated endpoint key paired with
    /// the process-env URL (a provider key is refused on loopback, P4).
    #[test]
    #[serial_test::serial(env)]
    fn flag_unset_openrouter_arm_reaches_listener() {
        let _iso = isolate_cloud_env();
        let sink = ConnProbe::serve_model();
        let _origins = loopback_builtins(&sink);
        let cloud = ConnProbe::serve_model();
        let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
        let _base = TempEnv::set("OPENROUTER_BASE_URL", &cloud.url());

        let result = run_complete(&cloud_only_config());
        assert!(
            cloud.accepts() >= 1,
            "OpenRouter arm not reached: {result:?}"
        );
        assert_eq!(result.as_deref(), Ok("probe-ok"));
    }

    /// DoD-3 (RED): the Gemini cascade arm opens no connection under the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_blocks_gemini_fallback_arm() {
        let _iso = isolate_cloud_env();
        let gemini = ConnProbe::serve_model();
        let _origins = loopback_builtins(&gemini);
        let _key = TempEnv::set("GEMINI_API_KEY", "test-gemini-key-not-real");
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");

        let result = run_complete(&cloud_only_config());
        assert_eq!(
            gemini.accepts(),
            0,
            "Gemini arm connected under LEDGERFUL_NO_NETWORK: {result:?}"
        );
        assert_eq!(result, Err(NO_NETWORK_FORBIDDEN.to_string()));
    }

    /// DoD-4 (RED): direct `gemini_complete` opens no connection under the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_blocks_direct_gemini_complete() {
        let _iso = isolate_cloud_env();
        let gemini = ConnProbe::serve_model();
        let _origins = loopback_builtins(&gemini);
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");
        let config = crate::config::model::GeminiConfig {
            api_key: Some("test-gemini-key-not-real".to_string()),
            timeout_secs: Some(5),
            ..Default::default()
        };

        let result = gemini_complete(&config, &test_messages(), &CompletionOptions::default());
        assert_eq!(
            gemini.accepts(),
            0,
            "direct Gemini connected under LEDGERFUL_NO_NETWORK: {result:?}"
        );
        assert_eq!(result, Err(NO_NETWORK_FORBIDDEN.to_string()));
    }

    /// DoD-5 (RED on message): a loopback local arm names the flag, not "unreachable".
    #[test]
    #[serial_test::serial(env)]
    fn no_network_local_arm_reports_reason() {
        let _iso = isolate_cloud_env();
        let local = ConnProbe::serve_model();
        let config = test_config(&local.url());
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");

        let result = run_complete(&config);
        assert_eq!(local.accepts(), 0, "local arm connected: {result:?}");
        assert_eq!(result, Err(NO_NETWORK_FORBIDDEN.to_string()));
    }

    /// DoD-5 (RED on message): the completion ping names the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_ping_reports_reason() {
        let _iso = isolate_cloud_env();
        let local = ConnProbe::serve_model();
        let config = test_config(&local.url());
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");

        let result = ping_completions(&config);
        assert_eq!(local.accepts(), 0, "ping connected: {result:?}");
        assert_eq!(result, Err(NO_NETWORK_FORBIDDEN.to_string()));
    }

    /// DoD-5 (RED): doctor's `/health` probe opens no socket under the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_health_probe_opens_no_socket() {
        let _iso = isolate_cloud_env();
        let local = ConnProbe::serve(r#"{"status":"ok","model_loaded":true}"#);
        let config = test_config(&local.url());
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");

        let result = probe_generation_health(&config);
        assert_eq!(local.accepts(), 0, "/health probe connected: {result:?}");
        assert_eq!(
            result,
            HealthProbeResult::Unreachable {
                detail: NO_NETWORK_MSG.to_string()
            }
        );
    }

    /// DoD-5 (CONTROL): with the flag unset `/health` is probed.
    #[test]
    #[serial_test::serial(env)]
    fn flag_unset_health_reaches_listener() {
        let _iso = isolate_cloud_env();
        let local = ConnProbe::serve(r#"{"status":"ok","model_loaded":true}"#);
        let config = test_config(&local.url());

        let result = probe_generation_health(&config);
        assert!(local.accepts() >= 1, "/health not probed: {result:?}");
        assert!(
            matches!(result, HealthProbeResult::Ready { .. }),
            "expected Ready, got {result:?}"
        );
    }

    /// DoD-5 / D2 acceptance (RED on message): a remote URL labelled local is
    /// never resolved or connected under the flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_remote_url_labelled_local_zero_connections() {
        let _iso = isolate_cloud_env();
        let remote = ConnProbe::serve_model();
        let _origins = loopback_builtins(&remote).with_test_resolver("model.test");
        let config = test_config(&format!("http://model.test:{}", remote.port()));
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");

        let result = run_complete(&config);
        assert_eq!(
            remote.accepts(),
            0,
            "remote-labelled-local connected: {result:?}"
        );
        assert_eq!(result, Err(NO_NETWORK_FORBIDDEN.to_string()));
    }

    /// DoD-5 (CONTROL twin): with the flag unset the remote URL labelled local
    /// is reached through the test resolver. 0614 D1: a repository-config URL
    /// on another origin needs the host allowlist.
    #[test]
    #[serial_test::serial(env)]
    fn flag_unset_remote_labelled_local_reaches_listener() {
        let _iso = isolate_cloud_env();
        let remote = ConnProbe::serve_model();
        let _origins = loopback_builtins(&remote).with_test_resolver("model.test");
        let _allow = TempEnv::set(
            "LEDGERFUL_MODEL_ALLOWED_ORIGINS",
            &format!("http://model.test:{}", remote.port()),
        );
        let config = test_config(&format!("http://model.test:{}", remote.port()));

        let result = run_complete(&config);
        assert!(remote.accepts() >= 1, "remote URL not reached: {result:?}");
        assert_eq!(result.as_deref(), Ok("probe-ok"));
    }

    /// Structural-pin rules for one production source text (`rel` is the path
    /// under `src/`, `/`-separated). Patterns are assembled so this file never
    /// matches itself.
    fn egress_pin_violations(rel: &str, prod: &str) -> Vec<String> {
        let u = "ureq::";
        let agent_patterns = [
            format!("{u}AgentBuilder::new"),
            format!("{u}builder"),
            format!("{u}agent"),
            format!("{u}get("),
            format!("{u}post("),
            format!("{u}request"),
            format!("{u}Agent::new"),
        ];
        let agent_allow = [
            "local_model/egress.rs",
            // Non-model egress (spec §2.6; out of D2 scope).
            "commands/doctor/binary_latest.rs",
            "commands/release/pins/fetch.rs",
            "commands/review.rs",
            "commands/update/binary.rs",
            "commands/usage.rs",
            "observability/prometheus.rs",
            // HTTP-call detector string literals, not calls.
            "coverage/services.rs",
        ];
        let probe_patterns = [
            format!("is_url_{}(", "reachable"),
            format!("is_host_port_{}(", "reachable"),
            format!("connect_{}(", "any"),
            format!("TcpStream::{}", "connect"),
        ];
        let probe_allow = ["util/network.rs", "local_model/egress.rs"];
        // Imported / bare forms (review R1 P3): word tokens, so a `use`
        // import followed by a bare call is still caught.
        let bare_agent_words = [
            format!("Agent{}::new", "Builder"),
            format!("Agent{}", "::new"),
        ];
        let socket_words = [format!("Tcp{}", "Stream"), format!("to_socket_{}", "addrs")];
        // Server-side sockets (local viz/web servers), not model egress.
        let socket_allow = [
            "util/network.rs",
            "local_model/egress.rs",
            "commands/viz_server.rs",
        ];
        let import_crates = [format!("u{}", "req"), format!("req{}", "west")];
        let reqwest_pattern = format!("{}::", "reqwest");
        let reqwest_allow = [
            "commands/web/server/middleware.rs",
            "commands/web/server/startup.rs",
            "coverage/services.rs",
        ];

        let mut violations = Vec::new();
        for line in prod.lines() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            for pat in &agent_patterns {
                if code.contains(pat.as_str()) && !agent_allow.contains(&rel) {
                    violations.push(format!("{rel}: {pat} — {}", code.trim()));
                }
            }
            for pat in &probe_patterns {
                if code.contains(pat.as_str()) && !probe_allow.contains(&rel) {
                    violations.push(format!("{rel}: {pat} — {}", code.trim()));
                }
            }
            if code.contains(reqwest_pattern.as_str()) && !reqwest_allow.contains(&rel) {
                violations.push(format!("{rel}: {reqwest_pattern} — {}", code.trim()));
            }
            for word in &bare_agent_words {
                if has_word(code, word) && !agent_allow.contains(&rel) {
                    violations.push(format!("{rel}: {word} — {}", code.trim()));
                }
            }
            for word in &socket_words {
                if has_word(code, word) && !socket_allow.contains(&rel) {
                    violations.push(format!("{rel}: {word} — {}", code.trim()));
                }
            }
            if is_use_line(code) {
                for krate in &import_crates {
                    let allow: &[&str] = if krate.starts_with('u') {
                        &agent_allow
                    } else {
                        &reqwest_allow
                    };
                    if has_word(code, krate) && !allow.contains(&rel) {
                        violations.push(format!("{rel}: use {krate} — {}", code.trim()));
                    }
                }
            }
        }
        violations
    }

    /// Production text of a source file, using Rust-aware boundaries: the file
    /// is parsed with `syn`, and every character inside the exact byte range of
    /// each item carrying `#[cfg(test)]` (recursively inside inline modules) is
    /// replaced with a space. Newlines are kept, so line numbers are preserved
    /// and production code sharing a line with a test item is still scanned.
    /// `Err` when the file does not parse or a range cannot be applied (fail
    /// closed; never a wider fallback mask).
    fn production_text(src: &str) -> Result<String, String> {
        let file = syn::parse_file(src).map_err(|e| e.to_string())?;
        // `syn::parse_file` strips a BOM and a `#!` line before lexing, so span
        // byte offsets are relative to the stripped text: shift them back.
        let bom = if src.starts_with('\u{feff}') {
            '\u{feff}'.len_utf8()
        } else {
            0
        };
        let shift = bom + file.shebang.as_ref().map_or(0, String::len);
        let mut spans = Vec::new();
        collect_cfg_test_spans(&file.items, &mut spans);
        let ranges = spans
            .into_iter()
            .map(
                |r| match (r.start.checked_add(shift), r.end.checked_add(shift)) {
                    (Some(start), Some(end)) => Ok(start..end),
                    _ => Err(format!("test item range {r:?} overflows")),
                },
            )
            .collect::<Result<Vec<_>, String>>()?;
        mask_ranges(src, &ranges)
    }

    /// Byte ranges (relative to the text `syn` lexed) of `#[cfg(test)]` items,
    /// recursing into non-test inline modules.
    fn collect_cfg_test_spans(items: &[syn::Item], spans: &mut Vec<std::ops::Range<usize>>) {
        use syn::spanned::Spanned;
        for item in items {
            let attrs: &[syn::Attribute] = match item {
                syn::Item::Const(i) => &i.attrs,
                syn::Item::Enum(i) => &i.attrs,
                syn::Item::ExternCrate(i) => &i.attrs,
                syn::Item::Fn(i) => &i.attrs,
                syn::Item::ForeignMod(i) => &i.attrs,
                syn::Item::Impl(i) => &i.attrs,
                syn::Item::Macro(i) => &i.attrs,
                syn::Item::Mod(i) => &i.attrs,
                syn::Item::Static(i) => &i.attrs,
                syn::Item::Struct(i) => &i.attrs,
                syn::Item::Trait(i) => &i.attrs,
                syn::Item::TraitAlias(i) => &i.attrs,
                syn::Item::Type(i) => &i.attrs,
                syn::Item::Union(i) => &i.attrs,
                syn::Item::Use(i) => &i.attrs,
                _ => &[],
            };
            if attrs.iter().any(is_cfg_test) {
                spans.push(item.span().byte_range());
            } else if let syn::Item::Mod(m) = item
                && let Some((_, inner)) = &m.content
            {
                collect_cfg_test_spans(inner, spans);
            }
        }
    }

    /// `src` with every character inside any of `ranges` (byte offsets into
    /// `src`) replaced by one space, except `'\n'`. One pass over the original
    /// text, so a masked multibyte character never shifts a later range. `Err`
    /// for an empty, reversed or out-of-bounds range, or one that does not
    /// start and end on a `char` boundary.
    fn mask_ranges(src: &str, ranges: &[std::ops::Range<usize>]) -> Result<String, String> {
        for r in ranges {
            if r.start >= r.end
                || r.end > src.len()
                || !src.is_char_boundary(r.start)
                || !src.is_char_boundary(r.end)
            {
                return Err(format!(
                    "test item range {r:?} cannot be applied to a {}-byte source",
                    src.len()
                ));
            }
        }
        Ok(src
            .char_indices()
            .map(|(i, c)| {
                if c != '\n' && ranges.iter().any(|r| r.contains(&i)) {
                    ' '
                } else {
                    c
                }
            })
            .collect())
    }

    /// Exactly `#[cfg(test)]` (conservative: other cfgs stay scanned).
    fn is_cfg_test(attr: &syn::Attribute) -> bool {
        attr.path().is_ident("cfg")
            && attr
                .meta
                .require_list()
                .is_ok_and(|list| list.tokens.to_string().trim() == "test")
    }

    /// Pin one source file: its violations, or `Err` when the file cannot be
    /// scanned (fail closed).
    fn pin_file(rel: &str, src: &str) -> Result<Vec<String>, String> {
        Ok(egress_pin_violations(rel, &production_text(src)?))
    }

    /// `word` occurs in `code` with no identifier character on either side.
    fn has_word(code: &str, word: &str) -> bool {
        let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
        code.match_indices(word).any(|(i, _)| {
            let before = code[..i].chars().next_back();
            let after = code[i + word.len()..].chars().next();
            !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
        })
    }

    /// A `use` declaration line (any visibility).
    fn is_use_line(code: &str) -> bool {
        let rest = code
            .strip_prefix("pub(crate) ")
            .or_else(|| code.strip_prefix("pub(super) "))
            .or_else(|| code.strip_prefix("pub "))
            .unwrap_or(code);
        rest.starts_with("use ")
    }

    /// DoD-8 (RED): deny-by-default structural pin. Model HTTP agents are built
    /// only in `local_model/egress.rs`; reachability sockets are opened only by
    /// `util/network.rs` and `egress.rs`. Other `ureq`/`reqwest` users are the
    /// non-model allowlist of spec §2.6.
    #[test]
    fn model_egress_structurally_pinned() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read src dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        assert!(files.len() > 100, "src walk found too few files");

        let mut violations = Vec::new();
        for path in files {
            let rel = path
                .strip_prefix(&root)
                .expect("under src")
                .to_string_lossy()
                .replace('\\', "/");
            if rel.starts_with("test_support/")
                || rel.ends_with("/tests.rs")
                || rel == "tests.rs"
                || rel.contains("/tests/")
            {
                continue;
            }
            let src = std::fs::read_to_string(&path)
                .expect("read source")
                .replace("\r\n", "\n");
            match pin_file(&rel, &src) {
                Ok(found) => violations.extend(found),
                Err(e) => violations.push(format!("{rel}: cannot be scanned (fail closed): {e}")),
            }
        }
        assert!(
            violations.is_empty(),
            "model network must go through local_model/egress.rs (0614 D2):\n  {}",
            violations.join("\n  ")
        );
    }

    /// Review R1 P3 (RED): imported forms are caught too — `use ureq::…` then
    /// `AgentBuilder::new`, `use reqwest::Client`, `use std::net::TcpStream`.
    #[test]
    fn model_egress_pin_catches_imported_forms() {
        let src = [
            "use ureq::AgentBuilder;",
            "use reqwest::Client;",
            "use std::net::TcpStream;",
            "use std::net::{SocketAddr, TcpStream as Sock};",
            "fn f() {",
            "    let a = AgentBuilder::new().build();",
            "    let b = Agent::new();",
            "    let c = Client::new();",
            "    let addrs = (\"h\", 1).to_socket_addrs();",
            "}",
        ]
        .join("\n");
        let got = egress_pin_violations("commands/some_model_feature.rs", &src);
        let joined = got.join("\n");
        for line in [
            "use ureq::AgentBuilder;",
            "use reqwest::Client;",
            "use std::net::TcpStream;",
            "use std::net::{SocketAddr, TcpStream as Sock};",
            "let a = AgentBuilder::new().build();",
            "let b = Agent::new();",
            "let addrs = (\"h\", 1).to_socket_addrs();",
        ] {
            assert!(
                got.iter().any(|v| v.ends_with(line)),
                "pin missed `{line}`; violations:\n{joined}"
            );
        }
        assert!(
            egress_pin_violations("util/network.rs", "use std::net::TcpStream;").is_empty(),
            "util/network.rs stays allowed"
        );
    }

    /// Review R2 (P2, RED): production code after a `#[cfg(test)] mod x;`
    /// declaration or an inline test module is still scanned; the test
    /// module body itself is not.
    #[test]
    fn model_egress_pin_scans_code_after_test_modules() {
        let u = "ureq::";
        let decl = format!(
            "use crate::x;\n#[cfg(test)]\nmod tests;\n\npub fn later() {{\n    let a = {u}AgentBuilder::new().build();\n}}\n"
        );
        let got = pin_file("commands/mcp/tools/mod.rs", &decl).expect("parses");
        assert!(
            got.iter()
                .any(|v| v.ends_with("let a = ureq::AgentBuilder::new().build();")),
            "constructor after `#[cfg(test)] mod tests;` was not scanned: {got:?}"
        );

        let inline = format!(
            "#[cfg(test)]\nmod tests {{\n    fn t() {{\n        let s = \"}}{{\";\n        let c = '}}';\n        let a = {u}agent();\n    }}\n}}\n\npub fn later() {{\n    let b = {u}agent();\n}}\n"
        );
        let got = pin_file("commands/some.rs", &inline).expect("parses");
        assert_eq!(
            got.len(),
            1,
            "inline test module body must be skipped and later code scanned: {got:?}"
        );
        assert!(got[0].ends_with("let b = ureq::agent();"), "{got:?}");
    }

    /// Review R3 (P2, RED): Rust-aware test-module boundaries. Production
    /// `ureq::agent()` after a test module holding a nested block comment or a
    /// raw byte string is still caught; an unparsable file fails closed.
    #[test]
    fn model_egress_pin_nested_block_comment_boundary() {
        let nested_comment = r#"#[cfg(test)]
mod tests {
    /* outer /* inner */ { */
    fn t() {}
}

pub fn later() {
    let b = ureq::agent();
}
"#;
        let got = pin_file("commands/some.rs", nested_comment).expect("parses");
        assert!(
            got.iter().any(|v| v.ends_with("let b = ureq::agent();")),
            "nested block comment hid production code: {got:?}"
        );
    }

    #[test]
    fn model_egress_pin_raw_byte_string_boundary() {
        let raw_bytes = r##"#[cfg(test)]
mod tests {
    const B: &[u8] = br#"{"#;
    const C: &[u8] = br#"a"{"#;
    fn t() {
        let a = ureq::agent();
    }
}

pub fn later() {
    let b = ureq::agent();
}
"##;
        let got = pin_file("commands/some.rs", raw_bytes).expect("parses");
        assert_eq!(
            got.len(),
            1,
            "raw byte string: test body skipped, later code caught: {got:?}"
        );
        assert!(got[0].ends_with("let b = ureq::agent();"), "{got:?}");
    }

    #[test]
    fn model_egress_pin_unparsable_file_fails_closed() {
        let broken = "pub fn later( {\n    let b = 1;\n";
        assert!(
            pin_file("commands/broken.rs", broken).is_err(),
            "an unparsable file must fail the pin, not pass silently"
        );
    }

    /// 0624 item 1 (RED on base): production code that shares a physical line
    /// with a `#[cfg(test)]` item is still scanned; the item itself is not.
    #[test]
    fn model_egress_pin_scans_production_code_sharing_a_line_with_a_test_item() {
        let u = "ureq::";
        let production = format!("pub fn f() {{ let a = {u}agent(); }}");
        let test_mod = format!("#[cfg(test)] mod t {{ fn g() {{ let b = {u}get(\"x\"); }} }}");
        let test_fn = format!("#[cfg(test)] fn g() {{ let b = {u}get(\"x\"); }}");
        for (shape, src) in [
            ("before", format!("{production} {test_mod}\n")),
            ("after", format!("{test_mod} {production}\n")),
            (
                "test-fn-then-production",
                format!("{test_fn} {production}\n"),
            ),
        ] {
            let got = pin_file("commands/some.rs", &src).expect("parses");
            assert_eq!(
                got.len(),
                1,
                "{shape}: exactly the production call must be reported: {got:?}"
            );
            assert!(
                got[0].ends_with("let a = ureq::agent(); }") && !got[0].contains("ureq::get"),
                "{shape}: the test call must stay masked: {got:?}"
            );
        }

        // Control: a multi-line test module whose body calls the agent stays hidden.
        let hidden = format!(
            "#[cfg(test)]\nmod t {{\n    fn g() {{\n        let b = {u}agent();\n    }}\n}}\n"
        );
        let got = pin_file("commands/some.rs", &hidden).expect("parses");
        assert!(got.is_empty(), "test module body must stay masked: {got:?}");
    }

    /// 0624 item 1 (RED on base): `syn::parse_file` strips a BOM and a `#!`
    /// line before lexing, so span offsets must be shifted back onto the
    /// source; byte offsets must also survive multibyte text. Each fixture
    /// asserts the exact masked text (prefix intact, item blanked, suffix
    /// intact) as well as the single production violation.
    #[test]
    fn model_egress_pin_byte_mask_survives_bom_shebang_and_multibyte_text() {
        let u = "ureq::";
        let item = "#[cfg(test)] mod t {}";
        let item_multibyte = "#[cfg(test)] mod t { const X: &str = \"ü\"; }";
        let suffix = format!(" pub fn f() {{ let a = {u}agent(); }}\n");
        let mut failures = Vec::new();
        for (shape, prefix, item) in [
            ("bom", "\u{feff}", item),
            ("shebang", "#!/usr/bin/env run\n", item),
            ("multibyte", "const S: &str = \"é€\"; ", item_multibyte),
        ] {
            let src = format!("{prefix}{item}{suffix}");
            let expected = format!("{prefix}{}{suffix}", " ".repeat(item.chars().count()));
            match production_text(&src) {
                Ok(masked) if masked == expected => {}
                other => failures.push(format!(
                    "{shape}: masked boundary differs\n  want {expected:?}\n  got  {other:?}"
                )),
            }
            match pin_file("commands/some.rs", &src) {
                Ok(got) if got.len() == 1 && got[0].ends_with("let a = ureq::agent(); }") => {}
                other => failures.push(format!("{shape}: violations {other:?}")),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// 0624 item 1: the mask keeps every newline, applies several ranges in one
    /// pass over the original offsets, and fails closed on a range it cannot
    /// apply exactly (never a wider fallback).
    #[test]
    fn model_egress_pin_mask_preserves_lines_and_fails_closed() {
        let src = "ab\ncd\n";
        let masked = mask_ranges(src, std::slice::from_ref(&(1..4))).expect("in bounds");
        assert_eq!(masked, "a \n d\n");
        assert_eq!(masked.matches('\n').count(), src.matches('\n').count());
        // The first range holds a two-byte char; the second keeps its offset.
        assert_eq!(
            mask_ranges("é1\nab", &[0..2, 4..5]).as_deref(),
            Ok(" 1\n b")
        );
        assert!(
            mask_ranges("ab", std::slice::from_ref(&(0..99))).is_err(),
            "out of bounds"
        );
        assert!(
            mask_ranges("é", std::slice::from_ref(&(0..1))).is_err(),
            "inside a multibyte char"
        );
        assert!(
            mask_ranges("ab", std::slice::from_ref(&(1..1))).is_err(),
            "empty range"
        );
        let reversed = std::ops::Range { start: 2, end: 1 };
        assert!(mask_ranges("abc", &[reversed]).is_err(), "reversed range");
    }
}

/// 0614 PR-3 (D1): origin binding, dotenv scope and redirects.
#[path = "origin_tests.rs"]
mod origin_d1;

// --- 0751 default and backup ---

/// Publishes a machine answers choice and forgets it on drop.
struct Machine;

impl Machine {
    fn set(mode: crate::config::machine::AnswersMode) -> Self {
        use crate::local_model::egress;
        egress::publish_host_config(
            egress::begin_host_config_load(),
            std::iter::empty(),
            Some(mode),
        );
        Self
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        crate::local_model::egress::clear_host_config_origins();
    }
}

fn local_then_cloud() -> crate::config::machine::AnswersMode {
    crate::config::machine::AnswersMode::LocalThenCloud {
        provider: crate::config::model::Provider::OpenRouter,
        model: None,
    }
}

fn cloud_then_local() -> crate::config::machine::AnswersMode {
    crate::config::machine::AnswersMode::CloudThenLocal {
        provider: crate::config::model::Provider::OpenRouter,
        model: None,
    }
}

fn answering<'a>(server: &'a MockServer, status: u16, content: &str) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(status)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "choices": [{ "message": { "content": content } }]
            }));
    })
}

/// The answer, and how often the local and the cloud server were asked.
fn run_with_backup(
    mode: crate::config::machine::AnswersMode,
    local_status: u16,
    local_content: &str,
    cloud_status: u16,
    cloud_content: &str,
) -> (Result<String, String>, usize, usize) {
    let local = MockServer::start();
    let local_requests = answering(&local, local_status, local_content);
    let cloud = MockServer::start();
    let cloud_requests = answering(&cloud, cloud_status, cloud_content);
    let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
    let _machine = Machine::set(mode);
    // The hard deadline runs the request on another thread.
    let result = complete_with_hard_deadline(
        &test_config(&local.base_url()),
        &test_messages(),
        &CompletionOptions::default(),
        Some(5),
    )
    .map(|answer| answer.text);
    (result, local_requests.calls(), cloud_requests.calls())
}

#[test]
#[serial_test::serial(env)]
fn a_default_that_does_not_answer_asks_the_backup_once() {
    let _iso = isolate_cloud_env();
    for status in [401, 500] {
        let (answer, local, cloud) =
            run_with_backup(local_then_cloud(), status, "", 200, "from the cloud");
        assert_eq!(answer.as_deref(), Ok("from the cloud"), "{status}");
        assert_eq!((local, cloud), (1, 1), "{status}");

        let (answer, local, cloud) =
            run_with_backup(cloud_then_local(), 200, "from here", status, "");
        assert_eq!(answer.as_deref(), Ok("from here"), "{status}");
        assert_eq!((local, cloud), (1, 1), "{status}");
    }
}

#[test]
#[serial_test::serial(env)]
fn an_answer_or_a_wrong_request_leaves_the_backup_alone() {
    let _iso = isolate_cloud_env();
    for (status, content) in [(200, "fine"), (200, ""), (400, ""), (404, "")] {
        let (_, local, cloud) = run_with_backup(local_then_cloud(), status, content, 200, "backup");
        assert_eq!((local, cloud), (1, 0), "{status} {content:?}");
        let (_, local, cloud) = run_with_backup(cloud_then_local(), 200, "backup", status, content);
        assert_eq!((local, cloud), (0, 1), "{status} {content:?}");
    }
}

/// `"content": null` and a reply of another shape are answers: the question
/// stays where it was asked.
#[test]
#[serial_test::serial(env)]
fn a_null_or_unexpected_answer_leaves_the_backup_alone() {
    let _iso = isolate_cloud_env();
    for body in [
        serde_json::json!({ "choices": [{ "message": { "content": null }, "finish_reason": "length" }] }),
        serde_json::json!({ "choices": [{ "message": { "content": ["a", "b"] } }] }),
        serde_json::json!({ "error": "not today" }),
        serde_json::json!({ "error": { "code": 400, "message": "too long" } }),
    ] {
        let local = MockServer::start();
        let local_requests = local.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .path("/v1/chat/completions");
            then.status(200)
                .header("Content-Type", "application/json")
                .json_body(body.clone());
        });
        let cloud = MockServer::start();
        let cloud_requests = answering(&cloud, 200, "from the cloud");
        let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
        let _url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
        let _machine = Machine::set(local_then_cloud());
        let answer = complete_with_hard_deadline(
            &test_config(&local.base_url()),
            &test_messages(),
            &CompletionOptions::default(),
            Some(5),
        );
        assert!(answer.is_err(), "{body}");
        assert_eq!(
            (local_requests.calls(), cloud_requests.calls()),
            (1, 0),
            "{body}"
        );
    }
}

#[test]
#[serial_test::serial(env)]
fn a_forbidden_cloud_policy_asks_only_the_local_part() {
    let _iso = isolate_cloud_env();
    let _policy = TempEnv::set(
        crate::local_model::cloud_policy::CLOUD_POLICY_ENV,
        "forbidden",
    );
    let (answer, local, cloud) = run_with_backup(local_then_cloud(), 500, "", 200, "cloud");
    assert!(answer.is_err());
    assert_eq!((local, cloud), (1, 0));
    let (answer, local, cloud) = run_with_backup(cloud_then_local(), 200, "here", 200, "cloud");
    assert_eq!(answer.as_deref(), Ok("here"));
    assert_eq!((local, cloud), (1, 0));
}

#[test]
#[serial_test::serial(env)]
fn no_network_and_a_named_backend_never_switch() {
    let _iso = isolate_cloud_env();
    {
        let _flag = TempEnv::set(crate::util::network::NO_NETWORK_ENV, "1");
        for mode in [local_then_cloud(), cloud_then_local()] {
            let (answer, local, cloud) = run_with_backup(mode, 200, "a", 200, "b");
            assert!(answer.is_err());
            assert_eq!((local, cloud), (0, 0));
        }
    }
    // `--backend open-router`: that provider, and nothing after it.
    let _explicit = crate::local_model::egress::allow_explicit_cloud(
        crate::config::model::Provider::OpenRouter,
    );
    for mode in [local_then_cloud(), cloud_then_local()] {
        let (answer, local, cloud) = run_with_backup(mode, 200, "a", 500, "");
        assert!(answer.is_err());
        assert_eq!((local, cloud), (0, 1));
    }
}

#[test]
#[serial_test::serial(env)]
fn both_failing_names_both_reasons_the_default_first() {
    let _iso = isolate_cloud_env();
    for (mode, first, second) in [
        (local_then_cloud(), "returned 500", "returned 401"),
        (cloud_then_local(), "returned 401", "returned 500"),
    ] {
        let (answer, local, cloud) = run_with_backup(mode, 500, "", 401, "");
        let error = answer.expect_err("both fail");
        assert!(error.starts_with(super::backup::BOTH_FAILED), "{error}");
        let first = error.find(first).expect("default reason");
        let second = error.find(second).expect("backup reason");
        assert!(first < second, "{error}");
        assert_eq!((local, cloud), (1, 1));
    }
}

/// A default that uses up its time leaves the backup its own; a reply that is
/// not readable is no answer.
#[test]
#[serial_test::serial(env)]
fn a_slow_or_unreadable_default_leaves_the_backup_its_time() {
    let _iso = isolate_cloud_env();
    for slow in [true, false] {
        let local = MockServer::start();
        let local_requests = local.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .path("/v1/chat/completions");
            if slow {
                then.status(200)
                    .delay(std::time::Duration::from_secs(10))
                    .body("{}");
            } else {
                then.status(200).body("{\"choices\": [");
            }
        });
        let cloud = MockServer::start();
        let cloud_requests = cloud.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .path("/v1/chat/completions");
            then.status(200)
                .delay(std::time::Duration::from_millis(2600))
                .header("Content-Type", "application/json")
                .json_body(serde_json::json!({
                    "choices": [{ "message": { "content": "from the cloud" } }]
                }));
        });
        let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
        let _url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
        let _machine = Machine::set(local_then_cloud());
        let answer = complete_with_hard_deadline(
            &test_config(&local.base_url()),
            &test_messages(),
            &CompletionOptions::default(),
            Some(5),
        )
        .map(|answer| answer.text);
        assert_eq!(answer.as_deref(), Ok("from the cloud"), "slow: {slow}");
        assert_eq!(local_requests.calls(), 1, "slow: {slow}");
        assert_eq!(cloud_requests.calls(), 1, "slow: {slow}");
    }
}

/// OpenRouter reports a failed provider with HTTP 200 and an error object.
#[test]
#[serial_test::serial(env)]
fn an_error_inside_a_200_reply_asks_the_backup() {
    let _iso = isolate_cloud_env();
    let local = MockServer::start();
    let local_requests = answering(&local, 200, "here");
    let cloud = MockServer::start();
    let cloud_requests = cloud.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/chat/completions");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body(serde_json::json!({
                "error": { "code": 502, "message": "provider failed" }
            }));
    });
    let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &cloud.base_url());
    let _machine = Machine::set(cloud_then_local());
    let answer = complete_with_hard_deadline(
        &test_config(&local.base_url()),
        &test_messages(),
        &CompletionOptions::default(),
        Some(5),
    )
    .map(|answer| answer.text);
    assert_eq!(answer.as_deref(), Ok("here"));
    assert_eq!((local_requests.calls(), cloud_requests.calls()), (1, 1));
}

#[test]
#[serial_test::serial(env)]
fn a_cloud_default_without_a_key_asks_the_local_backup() {
    let _iso = isolate_cloud_env();
    let local = MockServer::start();
    let requests = answering(&local, 200, "here");
    let _machine = Machine::set(cloud_then_local());
    let answer = complete(
        &test_config(&local.base_url()),
        &test_messages(),
        &CompletionOptions::default(),
        Some(5),
    );
    assert_eq!(answer.as_deref(), Ok("here"));
    assert_eq!(requests.calls(), 1);
}

/// `[AskMeta] provider=` is taken from the answer, also without a local model.
#[test]
#[serial_test::serial(env)]
fn an_answer_names_the_provider_that_gave_it() {
    use crate::config::model::Provider;
    let _iso = isolate_cloud_env();
    let server = MockServer::start();
    let _requests = answering(&server, 200, "fine");
    let _key = TempEnv::set("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real");
    let _url = TempEnv::set("OPENROUTER_BASE_URL", &server.base_url());
    for (local, expected) in [
        (String::new(), Provider::OpenRouter),
        (server.base_url(), Provider::Local),
    ] {
        let answer = complete_with_hard_deadline(
            &test_config(&local),
            &test_messages(),
            &CompletionOptions::default(),
            Some(5),
        )
        .expect("answer");
        assert_eq!(answer.provider, expected);
    }
}

#[test]
fn advice_names_what_decides_the_local_address() {
    use super::complete::address_setting;
    let used = "http://127.0.0.1:9";
    let command = "ledgerful config models --answers local --url";
    let only = |wanted: &'static str, value: &'static str| {
        move |name: &str| (name == wanted).then(|| value.to_string())
    };
    assert!(address_setting(used, &|_| None).contains(command));
    assert!(address_setting(used, &|_| Some(" ".to_string())).contains(command));
    let general = only("LEDGERFUL_LOCAL_MODEL_URL", "http://127.0.0.1:9/");
    assert!(address_setting(used, &general).contains("LEDGERFUL_LOCAL_MODEL_URL"));
    let side = only("LEDGERFUL_LOCAL_GENERATION_URL", "http://127.0.0.1:9");
    assert!(address_setting(used, &side).contains("LEDGERFUL_LOCAL_GENERATION_URL"));
    // A project line for answers wins over the general variable.
    let other = only("LEDGERFUL_LOCAL_MODEL_URL", "http://127.0.0.1:10");
    assert_eq!(address_setting(used, &other), "the project config");
}
