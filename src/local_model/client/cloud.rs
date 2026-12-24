use crate::config::machine::AnswersMode;
use crate::config::model::credentials::{CredentialResolver, http_origin};
use crate::config::model::{LocalModelConfig, Provider};
use crate::local_model::egress::{self, EgressCredential};

/// Strip a pasted `ollama run ` CLI prefix from `ollama_cloud_model`.
pub(crate) fn normalize_ollama_cloud_model(raw: &str) -> &str {
    let trimmed = raw.trim();
    const PREFIX: &str = "ollama run ";
    match (trimmed.get(..PREFIX.len()), trimmed.get(PREFIX.len()..)) {
        (Some(head), Some(rest)) if head.eq_ignore_ascii_case(PREFIX) => rest.trim(),
        _ => trimmed,
    }
}

/// One cloud arm's single resolved endpoint: the only source for the arm's
/// eligibility, destination, outgoing credential and readiness (0614 D1, M-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedEndpoint {
    pub url: String,
    pub model: String,
    pub key: String,
    pub credential: EgressCredential,
}

/// A cloud arm's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloudArm {
    /// Not configured (no usable credential, URL or model).
    Absent,
    /// Configured and authorized for its destination.
    Ready(ResolvedEndpoint),
    /// Configured, but its credential may not go to its destination. Holds
    /// the refusal text (names the origin only). Nothing is contacted.
    Refused(String),
}

impl CloudArm {
    pub(crate) fn is_configured(&self) -> bool {
        !matches!(self, CloudArm::Absent)
    }
}

/// Resolve `provider`'s cloud arm with the process environment and the
/// repository-root `.env` (provider keys only).
pub(crate) fn resolve_cloud_arm(provider: Provider, config: &LocalModelConfig) -> CloudArm {
    resolve_cloud_arm_with(provider, config, &CredentialResolver::from_process())
}

/// [`resolve_cloud_arm`] with an explicit resolver.
///
/// - Ollama Cloud: URL and model from the resolved config; provider key =
///   `ollama_cloud_api_key` (config → process env → root `.env`).
/// - OpenRouter: URL = process-env `OPENROUTER_BASE_URL`, else the built-in
///   origin; model = process-env `OPENROUTER_MODEL`; provider key
///   `OPENROUTER_API_KEY` (process env → root `.env`).
/// - Gemini: the built-in origin; key `GEMINI_API_KEY` (process env → root `.env`).
///
/// A provider key is used only at the provider's built-in origin. Otherwise a
/// dedicated endpoint key (process env only) is used when the destination is
/// exactly its paired origin. Any other combination is `Refused`.
pub(crate) fn resolve_cloud_arm_with(
    provider: Provider,
    config: &LocalModelConfig,
    resolver: &CredentialResolver,
) -> CloudArm {
    // A machine set to cloud answers uses its one provider; the others are
    // not tried.
    let pinned_model = match egress::machine_answers() {
        Some(AnswersMode::Cloud {
            provider: pinned,
            model,
        }) => {
            if pinned != provider {
                return CloudArm::Absent;
            }
            model
        }
        // Without a machine choice, a cloud --backend that stands in for a
        // local server reaches the named provider only (0747).
        _ => {
            if egress::explicit_cloud().is_some_and(|named| named != provider)
                && !super::complete::configured_local_url(config).is_empty()
            {
                return CloudArm::Absent;
            }
            None
        }
    };
    let non_empty = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let (url, model, provider_key) = match provider {
        Provider::OllamaCloud => {
            let Some(url) = non_empty(config.ollama_cloud_url.as_deref()) else {
                return CloudArm::Absent;
            };
            let model = config
                .ollama_cloud_model
                .as_deref()
                .map(normalize_ollama_cloud_model)
                .unwrap_or("");
            if model.is_empty() {
                return CloudArm::Absent;
            }
            (
                url,
                model.to_string(),
                non_empty(config.ollama_cloud_api_key.as_deref()),
            )
        }
        Provider::OpenRouter => (
            resolver
                .process_setting("OPENROUTER_BASE_URL")
                .unwrap_or_else(super::complete::openrouter_default_base),
            resolver
                .process_setting("OPENROUTER_MODEL")
                .or(pinned_model)
                .unwrap_or_else(|| "google/gemini-2.5-flash".to_string()),
            resolver
                .provider_key(Provider::OpenRouter, None)
                .map(|key| key.value),
        ),
        Provider::Gemini => (
            crate::gemini::api_base(),
            String::new(),
            resolver
                .provider_key(Provider::Gemini, None)
                .map(|key| key.value),
        ),
        Provider::Local => return CloudArm::Absent,
    };
    let origin = http_origin(&url);
    if let (Some(key), Some(origin)) = (&provider_key, &origin)
        && egress::is_builtin_origin(provider, origin)
    {
        return CloudArm::Ready(ResolvedEndpoint {
            url,
            model,
            key: key.clone(),
            credential: EgressCredential::ProviderKey,
        });
    }
    // A built-in provider destination carries only the provider key; without
    // one the arm is unconfigured (a dedicated endpoint key never goes there).
    if origin
        .as_ref()
        .is_some_and(|origin| egress::is_builtin_origin(provider, origin))
    {
        return CloudArm::Absent;
    }
    if let Some(paired) = resolver.endpoint_key(provider) {
        let credential = EgressCredential::EndpointKey {
            paired_origin: paired.paired_origin.clone(),
        };
        return match egress::authorize_origin(&url, Some(provider), &credential) {
            Ok(()) => CloudArm::Ready(ResolvedEndpoint {
                url,
                model,
                key: paired.value,
                credential,
            }),
            Err(text) => CloudArm::Refused(text),
        };
    }
    if provider_key.is_some() {
        // Not the built-in origin (or unparsable): the gate's refusal text.
        return match egress::authorize_origin(&url, Some(provider), &EgressCredential::ProviderKey)
        {
            Err(text) => CloudArm::Refused(text),
            Ok(()) => CloudArm::Refused(format!(
                "{}: the {} key is sent only to the provider's own origin.",
                crate::local_model::cloud_policy::CLOUD_POLICY_FORBIDDEN_CODE,
                label_of(provider)
            )),
        };
    }
    CloudArm::Absent
}

fn label_of(provider: Provider) -> &'static str {
    match provider {
        Provider::OllamaCloud => "Ollama Cloud",
        Provider::OpenRouter => "OpenRouter",
        Provider::Gemini => "Gemini",
        Provider::Local => "local model",
    }
}

/// Ollama Cloud is configured (ready or refused); see [`resolve_cloud_arm`].
pub fn has_ollama_cloud_fallback(config: &LocalModelConfig) -> bool {
    resolve_cloud_arm(Provider::OllamaCloud, config).is_configured()
}

#[cfg(test)]
mod tests {
    /// R2-P3 (RED): a multibyte character across the prefix length must not
    /// panic (fixed-offset byte slice).
    #[test]
    fn normalize_ollama_cloud_model_multibyte_no_panic() {
        assert_eq!(
            super::normalize_ollama_cloud_model("ollama runé-model"),
            "ollama runé-model"
        );
        assert_eq!(super::normalize_ollama_cloud_model("ëëëëëë"), "ëëëëëë");
        assert_eq!(
            super::normalize_ollama_cloud_model("OLLAMA RUN modèle:cloud"),
            "modèle:cloud"
        );
    }

    use super::normalize_ollama_cloud_model;

    #[test]
    #[serial_test::serial(env)]
    fn only_the_pinned_provider_is_considered() {
        use crate::local_model::egress;
        let config = crate::config::model::LocalModelConfig {
            ollama_cloud_url: Some("https://ollama.com/api".to_string()),
            ollama_cloud_model: Some("my-model".to_string()),
            ollama_cloud_api_key: Some("test-key".to_string()),
            ..Default::default()
        };
        let arm = || super::resolve_cloud_arm(super::Provider::OllamaCloud, &config);
        assert!(arm().is_configured());
        egress::publish_host_config(
            egress::begin_host_config_load(),
            std::iter::empty(),
            Some(crate::config::machine::AnswersMode::Cloud {
                provider: super::Provider::Gemini,
                model: None,
            }),
        );
        assert_eq!(arm(), super::CloudArm::Absent);
        {
            let _explicit = egress::allow_explicit_cloud(super::Provider::OllamaCloud);
            assert!(arm().is_configured());
        }
        assert_eq!(arm(), super::CloudArm::Absent);
        egress::clear_host_config_origins();
    }

    #[test]
    fn normalize_ollama_cloud_model_strips_cli_prefix() {
        assert_eq!(
            normalize_ollama_cloud_model("ollama run glm-5.3:cloud"),
            "glm-5.3:cloud"
        );
        assert_eq!(
            normalize_ollama_cloud_model("  Ollama Run  glm-5.3:cloud  "),
            "glm-5.3:cloud"
        );
        assert_eq!(
            normalize_ollama_cloud_model("glm-5.3:cloud"),
            "glm-5.3:cloud"
        );
    }
}
