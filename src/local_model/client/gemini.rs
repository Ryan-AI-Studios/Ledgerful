use crate::config::model::GeminiConfig;
use crate::config::model::Provider;
use crate::gemini::DEFAULT_GEMINI_TIMEOUT_SECS;
use crate::local_model::client::types::{ChatMessage, CompletionOptions};
use crate::local_model::cloud_policy::{deny_if_forbidden, deny_if_not_pinned};
use crate::local_model::egress::QuietSend;
use std::time::Duration;

const GEMINI_FAST_MODEL: &str = "gemini-3.1-flash-lite";

/// Effective ureq read timeout for Gemini completions.
///
/// Honors `config.timeout_secs` when set (including short cloud-fallback
/// budgets from `complete`); otherwise [`DEFAULT_GEMINI_TIMEOUT_SECS`] (120).
/// No floor at 300 — cloud fallback after local fail must stay 15-class (0158 H1).
pub(crate) fn gemini_read_timeout_secs(config: &GeminiConfig) -> u64 {
    config.timeout_secs.unwrap_or(DEFAULT_GEMINI_TIMEOUT_SECS)
}

/// Lightweight Gemini completion that returns the response text.
/// Used by the semantic extractor's `--fast` mode to bypass the local model.
///
/// Sanitizes message bodies once before the network call. Blocked under
/// `CloudPolicy::Forbidden` (`cloud_policy_forbidden`).
pub fn gemini_complete(
    config: &GeminiConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
) -> Result<String, String> {
    deny_if_forbidden("direct gemini_complete blocked")?;
    let sanitized: Vec<ChatMessage> = messages
        .iter()
        .map(|m| ChatMessage {
            role: m.role.clone(),
            content: crate::gemini::sanitize::sanitize_for_egress(&m.content).sanitized,
        })
        .collect();
    gemini_complete_unsanitized(config, &sanitized, options)
}

/// Gemini completion when the caller has already sanitized messages
/// (avoids double-mangle on the complete() cloud-fallback path).
pub fn gemini_complete_unsanitized(
    config: &GeminiConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
) -> Result<String, String> {
    deny_if_forbidden("direct gemini_complete blocked")?;
    deny_if_not_pinned(Provider::Gemini)?;

    let api_key = crate::config::model::credentials::gemini_api_key(config.api_key.as_deref())
        .ok_or_else(|| {
            "Gemini API key not configured. Set gemini.api_key in config.toml or GEMINI_API_KEY env var.".to_string()
        })?;

    let model = config
        .fast_model
        .as_deref()
        .filter(|m| !m.is_empty())
        .or_else(|| config.model.as_deref().filter(|m| !m.is_empty()))
        .unwrap_or(GEMINI_FAST_MODEL);

    let url = format!("{}/{model}:generateContent", crate::gemini::api_base());

    // Build Gemini request body from messages
    let system_parts: Vec<serde_json::Value> = messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| serde_json::json!({ "text": m.content }))
        .collect();

    let contents: Vec<serde_json::Value> = messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| {
            serde_json::json!({
                "role": m.role,
                "parts": [{ "text": m.content }]
            })
        })
        .collect();

    let mut body = serde_json::json!({
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": options.max_tokens,
            "temperature": options.temperature,
        }
    });

    if let Some(system) = system_parts.first() {
        body["system_instruction"] = serde_json::json!({ "parts": [system] });
    }

    let timeout = gemini_read_timeout_secs(config);
    let agent = crate::local_model::egress::authorize(&crate::local_model::egress::ModelTarget {
        url: &url,
        label: "Gemini",
        provider: Some(crate::config::model::Provider::Gemini),
        credential: &crate::local_model::egress::EgressCredential::ProviderKey,
    })
    .map_err(|refusal| refusal.to_string())?
    .agent(crate::local_model::egress::ModelTimeouts {
        connect: Some(Duration::from_secs(5)),
        read: Some(Duration::from_secs(timeout)),
        write: Some(Duration::from_secs(30)),
    });

    let mut last_error = String::new();
    let mut delay = 2u64;

    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(delay));
            delay = delay.saturating_mul(2).min(30);
        }

        match agent
            .post(&url)
            .set("x-goog-api-key", &api_key)
            .send_json_quiet(&body)
        {
            Ok(response) => {
                // 0614 P6: model POSTs follow no redirect.
                crate::local_model::egress::refuse_redirect("Gemini", response.status())?;
                let value: serde_json::Value = response
                    .into_json()
                    .map_err(|e| format!("Failed to parse Gemini response: {e}"))?;

                if let Some(error) = value.get("error") {
                    let code = error.get("code").and_then(|c| c.as_u64()).unwrap_or(0);
                    let msg = error
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("Unknown Gemini error");
                    return Err(format!("Gemini API error {code}: {msg}"));
                }

                return value["candidates"][0]["content"]["parts"][0]["text"]
                    .as_str()
                    .map(|s| s.to_string())
                    .ok_or_else(|| format!("No text in Gemini response: {value}"));
            }
            Err(ureq::Error::Status(503, _)) => {
                last_error = "Gemini 503 (model overloaded)".to_string();
                continue;
            }
            Err(ureq::Error::Status(429, response)) => {
                let msg = response.into_string().unwrap_or_default();
                return Err(format!(
                    "Gemini API quota exhausted (429). Check your API key limits.\n{}",
                    msg.chars().take(200).collect::<String>()
                ));
            }
            Err(ureq::Error::Status(code, response)) => {
                let msg = response.into_string().unwrap_or_default();
                return Err(format!(
                    "Gemini API error {code}: {}",
                    msg.chars().take(200).collect::<String>()
                ));
            }
            Err(ureq::Error::Transport(e)) => {
                last_error = format!(
                    "Gemini HTTP error: {}",
                    crate::local_model::egress::transport_reason(&e)
                );
            }
        }
    }

    Err(format!(
        "Gemini request failed after 3 retries: {last_error}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_model::client::DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS;

    #[test]
    fn gemini_read_timeout_honors_short_cloud_fallback_budget() {
        // complete() cloud-fallback stamps Some(cloud_timeout); must not floor to 300.
        let cfg = GeminiConfig {
            timeout_secs: Some(DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS),
            ..Default::default()
        };
        assert_eq!(gemini_read_timeout_secs(&cfg), 15);
        assert_eq!(
            gemini_read_timeout_secs(&cfg),
            DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS
        );
    }

    #[test]
    fn gemini_read_timeout_default_is_120_class_not_300() {
        // Primary-class default when unset (semantic fast / default config).
        let cfg = GeminiConfig::default();
        assert_eq!(cfg.timeout_secs, None);
        assert_eq!(gemini_read_timeout_secs(&cfg), DEFAULT_GEMINI_TIMEOUT_SECS);
        assert_eq!(gemini_read_timeout_secs(&cfg), 120);
    }

    #[test]
    fn gemini_read_timeout_honors_explicit_config() {
        let cfg = GeminiConfig {
            timeout_secs: Some(90),
            ..Default::default()
        };
        assert_eq!(gemini_read_timeout_secs(&cfg), 90);
        let cfg2 = GeminiConfig {
            timeout_secs: Some(1),
            ..Default::default()
        };
        assert_eq!(gemini_read_timeout_secs(&cfg2), 1);
    }
}
