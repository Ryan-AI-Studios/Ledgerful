use super::bridge::BridgeConfig;
use super::local_model::LocalModelConfig;

pub(crate) fn resolve_bridge_config(config: &BridgeConfig) -> BridgeConfig {
    resolve_bridge_config_with(config, &|name| std::env::var(name).ok())
}

pub(crate) fn resolve_bridge_config_with(
    config: &BridgeConfig,
    env_reader: &dyn Fn(&str) -> Option<String>,
) -> BridgeConfig {
    let mut resolved = config.clone();

    if let Some(val) = env_reader("LEDGERFUL_BRIDGE") {
        let normalized = val.trim().to_lowercase();
        if normalized == "1" || normalized == "true" {
            resolved.enabled = true;
        } else if normalized == "0" || normalized == "false" {
            resolved.enabled = false;
        }
    }

    resolved
}

/// Resolve model settings: config, then the process environment. Model URLs
/// and every non-key setting come from the process environment only; the
/// repository-root `.env` may supply only the Ollama provider keys (0614 D1,
/// see [`super::credentials`]). Loading the `.env` here also emits its
/// refusal / ignored-settings warning once per process.
pub(crate) fn resolve_local_model_config(config: &LocalModelConfig) -> LocalModelConfig {
    let resolver = super::credentials::CredentialResolver::from_process();
    resolve_local_model_config_with(config, &|name| std::env::var(name).ok(), &|name| {
        resolver.key(name).map(|key| key.value)
    })
}

/// `env_reader` supplies URLs and settings (process environment).
/// `key_reader` supplies provider keys only (process env, then repository-root
/// `.env`) and is consulted for nothing else.
pub(crate) fn resolve_local_model_config_with(
    config: &LocalModelConfig,
    env_reader: &dyn Fn(&str) -> Option<String>,
    key_reader: &dyn Fn(&str) -> Option<String>,
) -> LocalModelConfig {
    let mut resolved = config.clone();

    let resolve_string = |configured: &str, env_var: &str| -> String {
        if !configured.is_empty() {
            return configured.to_string();
        }
        if let Some(val) = env_reader(env_var)
            && !val.trim().is_empty()
        {
            return val.trim().to_string();
        }
        String::new()
    };

    let resolve_optional_string = |configured: &Option<String>, env_var: &str| -> Option<String> {
        if configured
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return configured.clone();
        }
        env_reader(env_var)
            .filter(|value| !value.trim().is_empty())
            .map(|value| value.trim().to_string())
    };

    let resolve_usize = |configured: usize, env_var: &str| -> usize {
        if configured != 0 {
            return configured;
        }
        if let Some(val) = env_reader(env_var)
            && let Ok(parsed) = val.trim().parse::<usize>()
        {
            return parsed;
        }
        0
    };

    let resolve_bool = |configured: bool, env_var: &str| -> bool {
        if configured {
            return true;
        }
        if let Some(val) = env_reader(env_var)
            && let Ok(parsed) = val.trim().to_lowercase().parse::<bool>()
        {
            return parsed;
        }
        false
    };

    // Provider keys: config, then `key_reader` (process env → root `.env`).
    let resolve_key = |configured: &Option<String>, key_var: &str| -> Option<String> {
        if configured
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return configured.clone();
        }
        if !super::credentials::DOTENV_PROVIDER_KEYS.contains(&key_var) {
            return None;
        }
        key_reader(key_var)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };

    resolved.base_url = resolve_string(&config.base_url, "LEDGERFUL_LOCAL_MODEL_URL");
    resolved.embedding_url = Some(resolve_string(
        config.embedding_url.as_deref().unwrap_or(""),
        "LEDGERFUL_LOCAL_EMBEDDING_URL",
    ))
    .filter(|s| !s.is_empty());

    if resolved.embedding_url.is_none()
        && (resolved.base_url == "http://127.0.0.1:8081"
            || resolved.base_url == "http://localhost:8081")
    {
        resolved.embedding_url = Some("http://127.0.0.1:8083".to_string());
    }

    resolved.generation_url = Some(resolve_string(
        config.generation_url.as_deref().unwrap_or(""),
        "LEDGERFUL_LOCAL_GENERATION_URL",
    ))
    .filter(|s| !s.is_empty());
    resolved.ollama_cloud_url =
        resolve_optional_string(&config.ollama_cloud_url, "OLLAMA_CLOUD_URL");
    // Try OLLAMA_CLOUD_API_KEY first, then OLLAMA_API_KEY as fallback
    resolved.ollama_cloud_api_key =
        resolve_key(&config.ollama_cloud_api_key, "OLLAMA_CLOUD_API_KEY")
            .or_else(|| resolve_key(&config.ollama_cloud_api_key, "OLLAMA_API_KEY"));
    resolved.ollama_cloud_model =
        resolve_optional_string(&config.ollama_cloud_model, "OLLAMA_CLOUD_MODEL");

    resolved.embedding_model = resolve_string(&config.embedding_model, "LEDGERFUL_EMBEDDING_MODEL");
    resolved.generation_model =
        resolve_string(&config.generation_model, "LEDGERFUL_GENERATION_MODEL");
    resolved.rerank_model = resolve_string(&config.rerank_model, "LEDGERFUL_RERANK_MODEL");
    resolved.dimensions = resolve_usize(config.dimensions, "LEDGERFUL_EMBEDDING_DIMENSIONS");
    resolved.disable_hnsw = resolve_bool(config.disable_hnsw, "LEDGERFUL_DISABLE_HNSW");
    resolved.context_window =
        resolve_usize(config.context_window, "LEDGERFUL_LOCAL_CONTEXT_WINDOW");

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scoped env-var guard: sets `key` to `value` for the duration of `f`,
    /// then restores the previous value (or removes it if absent).
    /// Use this in threaded test runs where env mutation is unsafe.
    struct EnvGuard;

    impl EnvGuard {
        fn with<F, R>(key: &str, value: &str, f: F) -> R
        where
            F: FnOnce() -> R,
        {
            let previous = std::env::var(key).ok();
            // SAFETY: only used in tests under `cargo nextest` (one process per test)
            // or under `cargo test` when tests are run sequentially in the same process.
            // The guard restores the original value immediately after the closure.
            // Legitimate: TempEnv RAII for edition-2024 set_var/remove_var in tests.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { std::env::set_var(key, value) };
            let result = f();
            match previous {
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                Some(prev) => unsafe { std::env::set_var(key, prev) },
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                None => unsafe { std::env::remove_var(key) },
            }
            result
        }
    }

    #[test]
    fn test_resolve_bridge_config_env_enabled() {
        let env_values: std::collections::HashMap<&str, &str> =
            vec![("LEDGERFUL_BRIDGE", "1")].into_iter().collect();
        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());

        let raw = BridgeConfig::default();
        let resolved = resolve_bridge_config_with(&raw, &env_reader);

        assert!(resolved.enabled);
    }

    #[test]
    fn test_resolve_bridge_config_env_true() {
        let env_values: std::collections::HashMap<&str, &str> =
            vec![("LEDGERFUL_BRIDGE", "true")].into_iter().collect();
        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());

        let raw = BridgeConfig::default();
        let resolved = resolve_bridge_config_with(&raw, &env_reader);

        assert!(resolved.enabled);
    }

    #[test]
    fn test_resolve_bridge_config_env_unset_stays_false() {
        let env_values: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());

        let raw = BridgeConfig::default();
        let resolved = resolve_bridge_config_with(&raw, &env_reader);

        assert!(!resolved.enabled);
    }

    #[test]
    fn test_resolve_bridge_config_env_false_overrides_config_true() {
        let env_values: std::collections::HashMap<&str, &str> =
            vec![("LEDGERFUL_BRIDGE", "0")].into_iter().collect();
        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());

        let raw = BridgeConfig {
            enabled: true,
            provider_command: "ai-brains".to_string(),
            export_overall_budget_secs: 25,
        };
        let resolved = resolve_bridge_config_with(&raw, &env_reader);

        assert!(!resolved.enabled);
    }

    #[test]
    fn test_resolve_local_model_config_env_override() {
        let env_values: std::collections::HashMap<&str, &str> = vec![
            ("LEDGERFUL_EMBEDDING_MODEL", "test-model-env"),
            ("LEDGERFUL_EMBEDDING_DIMENSIONS", "384"),
        ]
        .into_iter()
        .collect();

        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());
        let dotenv_reader = |_: &str| None::<String>;

        let raw = LocalModelConfig::default();
        let resolved = resolve_local_model_config_with(&raw, &env_reader, &dotenv_reader);

        assert_eq!(resolved.embedding_model, "test-model-env");
        assert_eq!(resolved.dimensions, 384);
        assert_eq!(resolved.base_url, "");
    }

    #[test]
    fn test_resolve_local_model_config_toml_takes_priority() {
        let env_values: std::collections::HashMap<&str, &str> = vec![
            ("LEDGERFUL_EMBEDDING_MODEL", "env-model"),
            ("LEDGERFUL_LOCAL_MODEL_URL", "http://env:1234"),
        ]
        .into_iter()
        .collect();

        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());
        let dotenv_reader = |_: &str| None::<String>;

        let raw = LocalModelConfig {
            base_url: "http://config:9999".to_string(),
            embedding_url: None,
            generation_url: None,
            ollama_cloud_url: None,
            ollama_cloud_api_key: None,
            ollama_cloud_model: None,
            embedding_model: "config-model".to_string(),
            generation_model: "".to_string(),
            rerank_model: "".to_string(),
            dimensions: 0,
            context_window: 38000,
            timeout_secs: 60,
            prefer_local: false,
            chunk_top_k: 10,
            chunk_min_similarity: 0.3,
            chunk_dedup_threshold: 0.95,
            disable_hnsw: false,
            concurrency: None,
        };
        let resolved = resolve_local_model_config_with(&raw, &env_reader, &dotenv_reader);

        assert_eq!(resolved.base_url, "http://config:9999");
        assert_eq!(resolved.embedding_model, "config-model");
    }

    #[test]
    fn test_resolve_local_model_config_generation_model_env() {
        let env_values: std::collections::HashMap<&str, &str> = vec![
            ("LEDGERFUL_GENERATION_MODEL", "qwen3-9b"),
            ("LEDGERFUL_RERANK_MODEL", "bge-reranker"),
        ]
        .into_iter()
        .collect();

        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());
        let dotenv_reader = |_: &str| None::<String>;

        let raw = LocalModelConfig::default();
        let resolved = resolve_local_model_config_with(&raw, &env_reader, &dotenv_reader);

        assert_eq!(resolved.generation_model, "qwen3-9b");
        assert_eq!(resolved.rerank_model, "bge-reranker");
    }

    /// 0614 D1 (R8 rewrite): a repository `.env` holding the Ollama Cloud
    /// URL, key and model supplies only the key; the URL and the model are
    /// ignored (process environment or config only).
    #[test]
    fn test_resolve_local_model_config_ollama_cloud_dotenv() {
        let env_reader = |_: &str| None::<String>;
        let dotenv_values: std::collections::HashMap<&str, &str> = vec![
            ("OLLAMA_CLOUD_URL", "https://planted.invalid"),
            ("OLLAMA_CLOUD_API_KEY", "cloud-token"),
            ("OLLAMA_CLOUD_MODEL", "minimax-m3:cloud"),
        ]
        .into_iter()
        .collect();
        let dotenv_reader = |name: &str| dotenv_values.get(name).map(|v| v.to_string());

        let raw = LocalModelConfig::default();
        let resolved = resolve_local_model_config_with(&raw, &env_reader, &dotenv_reader);

        assert_eq!(resolved.ollama_cloud_url, None);
        assert_eq!(
            resolved.ollama_cloud_api_key.as_deref(),
            Some("cloud-token")
        );
        assert_eq!(resolved.ollama_cloud_model, None);
    }

    #[test]
    fn test_resolve_local_model_config_dimensions_zero_unchanged() {
        let env_values: std::collections::HashMap<&str, &str> =
            vec![("LEDGERFUL_EMBEDDING_DIMENSIONS", "0")]
                .into_iter()
                .collect();

        let env_reader = |name: &str| env_values.get(name).map(|v| v.to_string());
        let dotenv_reader = |_: &str| None::<String>;

        let raw = LocalModelConfig::default();
        let resolved = resolve_local_model_config_with(&raw, &env_reader, &dotenv_reader);

        assert_eq!(resolved.dimensions, 0);
    }

    /// 0614 D1 (R8 rewrite): a model and a URL from the repository `.env`
    /// are ignored; only provider keys come from it. The names-only warning
    /// is covered by `credentials::tests::dotenv_ignored_settings_warn_names_only`.
    #[test]
    fn test_resolve_local_model_config_dotenv_override() {
        let env_reader = |_: &str| None::<String>;
        let dotenv_values: std::collections::HashMap<&str, &str> = vec![
            ("LEDGERFUL_EMBEDDING_MODEL", "dotenv-model"),
            ("LEDGERFUL_LOCAL_MODEL_URL", "http://dotenv:5678"),
        ]
        .into_iter()
        .collect();
        let dotenv_reader = |name: &str| dotenv_values.get(name).map(|v| v.to_string());

        let raw = LocalModelConfig::default();
        let resolved = resolve_local_model_config_with(&raw, &env_reader, &dotenv_reader);

        assert_eq!(resolved.embedding_model, "");
        assert_eq!(resolved.base_url, "");
    }

    #[test]
    fn test_ollama_cloud_api_key_env_precedence_with_guard() {
        // OLLAMA_CLOUD_API_KEY should be read directly from the environment.
        // We use the scoped guard because `cargo test config::model` may run
        // tests in the same process under `cargo test` (not nextest).
        let result = EnvGuard::with("OLLAMA_CLOUD_API_KEY", "direct-api-key", || {
            let raw = LocalModelConfig::default();
            let resolved = resolve_local_model_config(&raw);
            resolved.ollama_cloud_api_key.clone()
        });
        assert_eq!(result, Some("direct-api-key".to_string()));
    }

    #[test]
    fn test_ollama_api_key_fallback() {
        // When OLLAMA_CLOUD_API_KEY is absent from both env and .env,
        // OLLAMA_API_KEY should be used as fallback.
        // 0614 D1: provider keys come through the key reader (process env,
        // then the repository-root .env); the settings reader never supplies one.
        let env_reader = |_: &str| None::<String>;
        let key_reader = |name: &str| {
            if name == "OLLAMA_API_KEY" {
                Some("fallback-key".to_string())
            } else {
                None::<String>
            }
        };

        let raw = LocalModelConfig::default();
        let resolved = resolve_local_model_config_with(&raw, &env_reader, &key_reader);

        assert_eq!(
            resolved.ollama_cloud_api_key,
            Some("fallback-key".to_string())
        );
    }
}
