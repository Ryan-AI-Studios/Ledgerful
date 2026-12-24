//! The backup model of the machine setting (track 0751): asked only when the
//! default did not answer. Every completion goes through
//! [`default_then_backup`].

use super::cloud::{CloudArm, resolve_cloud_arm};
use super::complete::NO_MODEL_CONFIGURED;
use crate::config::machine::AnswersMode;
use crate::config::model::{Config, Provider};
use crate::local_model::cloud_policy::{CloudPolicy, ForbiddenCause};
use crate::local_model::egress;

/// First words of the error when neither model answered.
pub(crate) const BOTH_FAILED: &str = "The default and the backup model both failed.";

/// Run `attempt` for the default and, when that did not answer, once more for
/// the backup. `attempt` must ask one model only: the one
/// [`egress::machine_answers`] names while it runs.
pub(crate) fn default_then_backup<T>(attempt: impl Fn() -> Result<T, String>) -> Result<T, String> {
    let Some(backup) = egress::machine_backup() else {
        return attempt();
    };
    // Offline, the attempt itself refuses; a forbidden cloud backup is not asked.
    let forbidden = CloudPolicy::forbidden_cause();
    let cloud_backup = matches!(backup, AnswersMode::Cloud { .. });
    if forbidden == Some(ForbiddenCause::NoNetwork)
        || (cloud_backup && forbidden == Some(ForbiddenCause::PolicyEnv))
    {
        return attempt();
    }
    let default = egress::machine_answers();
    let default_name = default.as_ref().map_or("the default", name_of);
    let (cause, reason) = if !cloud_backup && forbidden == Some(ForbiddenCause::PolicyEnv) {
        let reason = "cloud answers are not allowed here".to_string();
        (reason.clone(), reason)
    } else {
        match attempt() {
            Ok(answer) => return Ok(answer),
            Err(error) => match no_answer_reason(&error) {
                Some(reason) => (error, reason),
                None => return Err(error),
            },
        }
    };
    let backup_name = name_of(&backup);
    eprintln!(
        "The default, {default_name}, did not answer ({reason}). Asking the backup, {backup_name}."
    );
    let _only = egress::override_answers(backup);
    attempt().map_err(|error| {
        format!("{BOTH_FAILED}\nDefault ({default_name}): {cause}\nBackup ({backup_name}): {error}")
    })
}

fn name_of(mode: &AnswersMode) -> &'static str {
    match mode {
        AnswersMode::Cloud { provider, .. } => provider.display_name(),
        _ => "the local model",
    }
}

/// The default and the backup by name, when this machine has both.
pub(crate) fn backup_names() -> Option<(&'static str, &'static str)> {
    let backup = egress::machine_backup()?;
    let default = egress::machine_answers()?;
    Some((name_of(&default), name_of(&backup)))
}

/// Whether `provider` has no usable key or settings here.
pub(crate) fn cloud_key_missing(provider: Provider, config: &Config) -> bool {
    if provider == Provider::Gemini
        && crate::config::model::credentials::gemini_api_key(config.gemini.api_key.as_deref())
            .is_some()
    {
        return false;
    }
    let _only = egress::override_answers(AnswersMode::Cloud {
        provider,
        model: None,
    });
    !matches!(
        resolve_cloud_arm(provider, &config.local_model),
        CloudArm::Ready(_)
    )
}

/// Why `error` means the model did not answer, `None` when it did answer or
/// the request itself was wrong or refused. The texts matched here are the
/// ones the completion and Gemini clients write, anchored at their start, so
/// a response body cannot change the result.
fn no_answer_reason(error: &str) -> Option<String> {
    let starts = |prefix: &str| error.starts_with(prefix);
    if error == NO_MODEL_CONFIGURED {
        return Some("no key or model is configured for it".to_string());
    }
    if starts("No Gemini API key found") || starts("Gemini API key not configured") {
        return Some("no key is configured".to_string());
    }
    if starts("First byte timeout") || starts("Hard timeout") {
        return Some("it timed out".to_string());
    }
    // The connection broke off, or the reply is not JSON at all.
    if starts("Failed to parse completion response")
        || starts("Failed to parse Ollama native response")
        || starts("Failed to parse Gemini response")
    {
        return Some("its reply broke off or was not readable".to_string());
    }
    if starts("Gemini API quota exhausted (429)") {
        return status_reason(429);
    }
    if starts("Gemini service unavailable after") {
        return status_reason(503);
    }
    if starts("Gemini request failed after") || starts("Gemini HTTP error: ") {
        return Some("it is not reachable".to_string());
    }
    if let Some(rest) = error.strip_prefix("Reply carried error ") {
        return status_reason(leading_code(rest)?);
    }
    if let Some(rest) = error.strip_prefix("Gemini API error ") {
        let code = leading_code(rest)?;
        // Gemini refuses a wrong key with 400.
        if code == 400 && (rest.contains("API key not valid") || rest.contains("API_KEY_INVALID")) {
            return Some("the key was refused".to_string());
        }
        return status_reason(code);
    }
    let rest = [
        "Local model server",
        "Ollama Cloud fallback",
        "OpenRouter fallback",
    ]
    .iter()
    .find_map(|label| error.strip_prefix(label))?;
    if rest.starts_with(" not reachable at ")
        || (rest.starts_with(" at ") && rest.contains(" is unreachable"))
    {
        Some("it is not reachable".to_string())
    } else if rest.starts_with(" timed out ") {
        Some("it timed out".to_string())
    } else if rest.starts_with(" rate limited") {
        status_reason(429)
    } else {
        status_reason(leading_code(rest.strip_prefix(" returned ")?)?)
    }
}

fn leading_code(text: &str) -> Option<u16> {
    text.split(':').next()?.parse().ok()
}

fn status_reason(code: u16) -> Option<String> {
    matches!(code, 401 | 402 | 403 | 408 | 409 | 429 | 500..=599)
        .then(|| format!("it returned HTTP {code}"))
}

#[cfg(test)]
mod tests {
    use super::{NO_MODEL_CONFIGURED, no_answer_reason};

    #[test]
    fn only_a_model_that_did_not_answer_switches() {
        for error in [
            NO_MODEL_CONFIGURED,
            "Local model server at http://127.0.0.1:1 is unreachable. Start the server there, or change its address: ledgerful config models --answers local --url \"<address>\"",
            "Local model server not reachable at http://127.0.0.1:1 \u{2014} refused",
            "Local model server timed out after 5s",
            "Local model server returned 500: boom",
            "Local model server returned 503: busy",
            "OpenRouter fallback returned 401: nope",
            "OpenRouter fallback returned 402: no credit",
            "Ollama Cloud fallback returned 409: conflict",
            "Ollama Cloud fallback rate limited. Wait a moment or check your quota/credits.",
            "First byte timeout: model did not begin responding within 15s",
            "Hard timeout: request did not complete within 5s",
            "Failed to parse completion response: eof",
            "Failed to parse Ollama native response: timed out reading response",
            "Failed to parse Gemini response: eof",
            "Reply carried error 502: provider failed",
            "Gemini API error 403: denied",
            "Gemini API error 400: API key not valid. Please pass a valid API key.",
            "Gemini HTTP error: refused",
            "No Gemini API key found. Set GEMINI_API_KEY",
        ] {
            assert!(no_answer_reason(error).is_some(), "{error}");
        }
        for error in [
            "Local model server returned 400: returned 500: in the body",
            "Local model server returned 404: no such model",
            "Local model server returned empty content (reasoning only: 3 chars)",
            "Local model server redirect refused",
            "No completion choices returned",
            "Reply carried error 400: error 502: in the message",
            "Unexpected completion response: invalid type: sequence, expected a string",
            "Unexpected Ollama native response: missing field `message`",
            "cloud_policy_forbidden: the key is sent only to its own origin",
            "Gemini API error 400: bad request",
            "No text in Gemini response: {}",
            "Cloud fallback exhausted.\nCloud: OpenRouter fallback returned empty message content",
        ] {
            assert!(no_answer_reason(error).is_none(), "{error}");
        }
    }
}
