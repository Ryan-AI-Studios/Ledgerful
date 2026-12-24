use super::backup::default_then_backup;
use super::cloud::{CloudArm, resolve_cloud_arm_with};
use super::completion_text;
use super::fallback_error;
use super::fallback_error::format_full_report;
use super::gemini::gemini_complete_unsanitized;
use super::ollama;
use super::openai;
use super::types::{self, ChatMessage, CompletionOptions, EndpointKind, EndpointTarget};
use super::util::{
    check_base_url_warnings, completion_target, transport_io_kind, transport_is_timeout,
};
use crate::config::machine::AnswersMode;
use crate::config::model::Provider;
use crate::config::model::credentials::CredentialResolver;
use crate::local_model::egress::QuietSend;

use crate::config::model::LocalModelConfig;
use crate::local_model::cloud_policy::{
    CloudPolicy, ForbiddenCause, MODEL_NETWORK_DISABLED_MSG, cloud_policy_forbidden_error,
};
use crate::local_model::egress::{self, ModelTarget, ModelTimeouts};
use std::time::{Duration, Instant};

/// Cap for Local TCP precheck and connect budgets (B2b / B3).
/// Cold delayed-accept routers need more than 500ms; connection refused
/// on loopback still returns immediately from the OS.
pub const LOCAL_TCP_PRECHECK_CAP_SECS: u64 = 30;

/// Cloud-fallback arm budget when CLI `--timeout` is omitted (M2 / B3b).
/// Must not inherit the local load budget (300).
pub const DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS: u64 = 15;

/// Extra seconds beyond primary (+ cloud cascade when configured) for the hard-deadline
/// wrapper so ureq can fire a specific error first (0160 M4 / TA15).
pub const HARD_DEADLINE_BUFFER_SECS: u64 = 5;

/// Cloud endpoints keep a short connect budget.
const CLOUD_CONNECT_TIMEOUT_SECS: u64 = 5;

/// Local TCP precheck / connect budget: `min(cap, effective)`.
fn local_tcp_budget_secs(effective_timeout: u64) -> u64 {
    std::cmp::min(LOCAL_TCP_PRECHECK_CAP_SECS, effective_timeout)
}

fn connect_timeout_secs(is_local: bool, effective_timeout: u64) -> u64 {
    if is_local {
        local_tcp_budget_secs(effective_timeout)
    } else {
        CLOUD_CONNECT_TIMEOUT_SECS
    }
}

/// Built-in OpenRouter API base used when `OPENROUTER_BASE_URL` is unset.
///
/// Test builds may redirect it via
/// `crate::test_support::provider_origins::TestProviderOrigins`.
pub fn openrouter_default_base() -> String {
    #[cfg(test)]
    {
        if let Some(base) = crate::test_support::provider_origins::openrouter_base() {
            return base;
        }
    }
    "https://openrouter.ai/api/v1".to_string()
}

/// Whether cloud credentials/config are present (ignores [`CloudPolicy`]).
/// Prefer [`has_cloud_fallback`] at call sites that must honor Forbidden.
pub fn has_cloud_fallback_credentials(config: &LocalModelConfig) -> bool {
    configured_cloud_arm_count(config) > 0
}

/// Cloud fallback is available only when credentials exist **and** policy allows.
/// Under `CloudPolicy::Forbidden`, always false (preflight honesty / zero cloud).
pub fn has_cloud_fallback(config: &LocalModelConfig) -> bool {
    if CloudPolicy::from_env().is_forbidden() {
        return false;
    }
    has_cloud_fallback_credentials(config)
}

/// Local or (when Allowed) cloud completion is configured.
/// Under Forbidden, cloud keys do not count as configured.
pub fn is_configured(config: &LocalModelConfig) -> bool {
    !config.base_url.is_empty() || config.generation_url.is_some() || has_cloud_fallback(config)
}

/// The configured local answer server, empty when none. A blank
/// `generation_url` does not hide `base_url`.
pub(crate) fn configured_local_url(config: &LocalModelConfig) -> &str {
    config
        .generation_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or(config.base_url.trim())
}

/// The cloud provider named with `--backend`, when it has no usable key or
/// settings. Nothing else may answer in its place.
pub(crate) fn named_cloud_without_key(config: &LocalModelConfig) -> Option<&'static str> {
    let (provider, missing) = match egress::explicit_cloud()? {
        named @ Provider::OpenRouter => (
            named,
            "OpenRouter was named with --backend, but OPENROUTER_API_KEY is not set. Set it, or leave out --backend.",
        ),
        named @ Provider::OllamaCloud => (
            named,
            "Ollama Cloud was named with --backend, but its key, URL or model is not set (OLLAMA_CLOUD_API_KEY, OLLAMA_CLOUD_URL, OLLAMA_CLOUD_MODEL). Set them, or leave out --backend.",
        ),
        Provider::Gemini | Provider::Local => return None,
    };
    let usable = resolve_cloud_arm_with(provider, config, &CredentialResolver::from_process())
        .is_configured();
    (!usable).then_some(missing)
}

/// The cloud provider a person chose: this machine's answers are `cloud`, or
/// the command line named one with `--backend`. A key or a project file is not
/// a choice (track 0747).
pub(crate) fn chosen_cloud() -> Option<Provider> {
    if let Some(AnswersMode::Cloud { provider, .. }) = egress::machine_answers() {
        return Some(provider);
    }
    if CloudPolicy::from_env().is_forbidden() {
        return None;
    }
    egress::explicit_cloud()
}

/// The local server this request goes to, empty when it goes to the cloud.
fn local_url_to_ask(config: &LocalModelConfig) -> &str {
    if chosen_cloud().is_some() {
        ""
    } else {
        configured_local_url(config)
    }
}

/// Whether a request can reach a cloud provider at all: only without a local
/// server to ask. A local model that fails is never replaced by the cloud.
fn cloud_in_reach(config: &LocalModelConfig) -> bool {
    local_url_to_ask(config).is_empty() && has_cloud_fallback(config)
}

/// How a person can allow the cloud after the local model failed. `None` when
/// no cloud provider is usable or the policy forbids it. `gemini_key_in_config`
/// is for `ask`, which also takes a Gemini key from the config.
///
/// The text starts with [`fallback_error::CLOUD_NOT_USED`] and must stay free
/// of the words that error classification matches on.
pub(crate) fn allow_cloud_hint(
    config: &LocalModelConfig,
    gemini_key_in_config: bool,
) -> Option<String> {
    let url = local_url_to_ask(config);
    if url.is_empty()
        || egress::explicit_cloud().is_some()
        || CloudPolicy::from_env().is_forbidden()
    {
        return None;
    }
    let resolver = CredentialResolver::from_process();
    let (provider, backend) = [
        (Provider::OllamaCloud, "ollama_cloud", "ollama-cloud"),
        (Provider::OpenRouter, "openrouter", "open-router"),
        (Provider::Gemini, "gemini", "gemini"),
    ]
    .into_iter()
    .find(|(provider, _, _)| {
        (*provider == Provider::Gemini && gemini_key_in_config)
            || matches!(
                resolve_cloud_arm_with(*provider, config, &resolver),
                CloudArm::Ready(_)
            )
    })
    .map(|(_, provider, backend)| (provider, backend))?;
    Some(format!(
        "{}. The local model server at {} failed, and only a person can allow the cloud.\n\
         Allow it for this computer: ledgerful config models --answers cloud --provider {provider}\n\
         Allow it as a backup on this computer: ledgerful config models --answers local --url \"<address>\" --backup cloud --backup-provider {provider}\n\
         Allow it for one question: ledgerful ask --backend {backend} \"<question>\"",
        fallback_error::CLOUD_NOT_USED,
        egress::shown_origin(url)
    ))
}

/// A local failure, with the way to allow the cloud when one is configured.
fn explain_local_failure(config: &LocalModelConfig, error: String) -> String {
    match allow_cloud_hint(config, false) {
        Some(hint) => format!("{error}\n{hint}"),
        None => error,
    }
}

/// Count configured cloud fallback arms (ready or refused by the origin gate;
/// ignores policy). A refused arm is reported when the cascade reaches it.
/// Used for hard-deadline sizing (0160 M4).
pub fn configured_cloud_arm_count(config: &LocalModelConfig) -> u64 {
    let resolver = CredentialResolver::from_process();
    [
        Provider::OllamaCloud,
        Provider::OpenRouter,
        Provider::Gemini,
    ]
    .into_iter()
    .filter(|provider| resolve_cloud_arm_with(*provider, config, &resolver).is_configured())
    .count() as u64
}

/// Outer hard-deadline seconds for [`complete_with_hard_deadline`].
///
/// **Formula (0160 M4):**
/// - When a cloud provider is in reach (no local server to ask, credentials
///   **and** policy allows; not mere credentials under `LEDGERFUL_CLOUD_POLICY=forbidden`):
///   `primary_timeout + (configured_cloud_arm_count * cloud_timeout) + HARD_DEADLINE_BUFFER_SECS`
///   so a full cloud cascade can finish under normal budgets and emit a multi-cause
///   report instead of opaque hard-timeout-only mid-cascade.
/// - Otherwise (a local server, no credentials or Forbidden):
///   `primary_timeout + HARD_DEADLINE_BUFFER_SECS` (legacy local-only).
///
/// `primary_timeout` / `cloud_timeout` match [`complete`]: `Some(n)` applies to all arms;
/// `None` uses config for local and [`DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS`] for cloud.
pub fn hard_deadline_secs(config: &LocalModelConfig, timeout_secs: Option<u64>) -> u64 {
    let primary_timeout = timeout_secs.unwrap_or(config.timeout_secs);
    let cloud_timeout = timeout_secs.unwrap_or(DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS);
    // Must match complete_with_options cloud_ok path (policy-aware), not credentials alone.
    if cloud_in_reach(config) {
        let arms = configured_cloud_arm_count(config);
        primary_timeout
            .saturating_add(arms.saturating_mul(cloud_timeout))
            .saturating_add(HARD_DEADLINE_BUFFER_SECS)
    } else {
        primary_timeout.saturating_add(HARD_DEADLINE_BUFFER_SECS)
    }
}

use ollama::ollama_native_num_predict;
use types::CompletionEndpoint;

/// Structured ping failure so doctor can classify via `ErrorKind` (no second TCP).
#[derive(Debug)]
pub(crate) struct CompletionPingFailure {
    pub message: String,
    pub url_empty: bool,
    pub ureq_kind: Option<ureq::ErrorKind>,
    pub io_kind: Option<std::io::ErrorKind>,
}

pub fn ping_completions(config: &LocalModelConfig) -> Result<String, String> {
    ping_completions_detailed(config).map_err(|e| e.message)
}

pub(crate) fn ping_completions_detailed(
    config: &LocalModelConfig,
) -> Result<String, CompletionPingFailure> {
    let check_url = config.generation_url.as_deref().unwrap_or(&config.base_url);
    if check_url.trim().is_empty() {
        return Err(CompletionPingFailure {
            message: "not configured".to_string(),
            url_empty: true,
            ureq_kind: None,
            io_kind: None,
        });
    }

    // 0614 D2: offline flag refuses before any DNS/TCP. Kinds stay those of an
    // unreachable server so doctor classification is unchanged.
    let target = match egress::authorize(&ModelTarget::model(check_url, "Local model server")) {
        Ok(target) => target,
        Err(refusal) => {
            return Err(CompletionPingFailure {
                message: refusal.to_string(),
                url_empty: false,
                ureq_kind: Some(ureq::ErrorKind::ConnectionFailed),
                io_kind: Some(std::io::ErrorKind::ConnectionRefused),
            });
        }
    };

    // Local TCP precheck uses min(30, effective) so delayed-accept cold routers
    // are not killed at 500ms (B2b). Connection refused on loopback stays fast.
    let precheck = Duration::from_secs(local_tcp_budget_secs(config.timeout_secs));
    if !target.probe(precheck) {
        return Err(CompletionPingFailure {
            message: format!(
                "Local model server at {} is unreachable",
                egress::shown_origin(check_url)
            ),
            url_empty: false,
            ureq_kind: Some(ureq::ErrorKind::ConnectionFailed),
            io_kind: Some(std::io::ErrorKind::ConnectionRefused),
        });
    }

    let url = if let Some(gen_url) = &config.generation_url {
        format!("{}/v1/chat/completions", gen_url)
    } else {
        format!("{}/v1/chat/completions", config.base_url)
    };
    tracing::debug!("Using completion origin: {}", egress::shown_origin(&url));

    let body = serde_json::json!({
        "model": config.generation_model,
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 1,
        "stream": false,
    });

    // Local connect budget matches complete path (B3); read uses full config timeout.
    let connect_secs = connect_timeout_secs(true, config.timeout_secs);
    let agent = target.agent(ModelTimeouts {
        connect: Some(Duration::from_secs(connect_secs)),
        read: Some(Duration::from_secs(config.timeout_secs)),
        write: Some(Duration::from_secs(30)),
    });

    let response = match agent
        .post(&url)
        .set("Content-Type", "application/json")
        .send_json_quiet(&body)
    {
        Ok(resp) if (300..400).contains(&resp.status()) => {
            // 0614 P6: model POSTs follow no redirect.
            return Err(CompletionPingFailure {
                message: "Local model server redirect refused".to_string(),
                url_empty: false,
                ureq_kind: Some(ureq::ErrorKind::HTTP),
                io_kind: None,
            });
        }
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(CompletionPingFailure {
                message: format!(
                    "{} server error ({})",
                    code,
                    body.chars().take(100).collect::<String>()
                ),
                url_empty: false,
                ureq_kind: Some(ureq::ErrorKind::HTTP),
                io_kind: None,
            });
        }
        Err(ureq::Error::Transport(inner)) => {
            let io_kind = transport_io_kind(&inner);
            if transport_is_timeout(&inner) {
                return Err(CompletionPingFailure {
                    message: format!("timed out after {}s", config.timeout_secs),
                    url_empty: false,
                    ureq_kind: Some(inner.kind()),
                    io_kind: Some(std::io::ErrorKind::TimedOut),
                });
            }
            return Err(CompletionPingFailure {
                message: format!("transport ({})", egress::transport_reason(&inner)),
                url_empty: false,
                ureq_kind: Some(inner.kind()),
                io_kind,
            });
        }
    };

    // Best-effort model name: read from response, fall back to configured model
    let model_name = response
        .into_json::<serde_json::Value>()
        .ok()
        .and_then(|v| {
            v.get("model")
                .and_then(|m| m.as_str().map(|s| s.to_string()))
        })
        .unwrap_or_else(|| config.generation_model.clone());

    Ok(model_name)
}

/// Parsed completion. Ask keeps `stop_reason`. `complete` returns `text` only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionText {
    pub text: String,
    pub stop_reason: Option<String>,
    /// Who answered: the local server or one cloud provider.
    pub provider: Provider,
}

/// True only when the provider stop reason is ASCII-case-insensitive `length`.
pub fn is_length_stop(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| reason.eq_ignore_ascii_case("length"))
}

pub fn complete(
    config: &LocalModelConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    timeout_secs_override: Option<u64>,
) -> Result<String, String> {
    default_then_backup(|| {
        complete_with_options(config, messages, options, timeout_secs_override, None)
    })
    .map(|output| output.text)
}

fn complete_with_options(
    config: &LocalModelConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    timeout_secs_override: Option<u64>,
    first_byte_secs: Option<u64>,
) -> Result<CompletionText, String> {
    // 0614 D2: no model network at all under LEDGERFUL_NO_NETWORK — neither the
    // local arm (whatever its URL) nor any cloud arm. Refuse before any probe.
    egress::check_offline().map_err(|refusal| refusal.to_string())?;
    let policy = CloudPolicy::from_env();
    let cloud_ok = has_cloud_fallback(config);

    // Local primary budget: explicit override or config (default 300).
    // Cloud fallback budget: explicit override or DEFAULT_CLOUD_FALLBACK (15)
    // so omitted CLI does not hang multi-minute on dead cloud keys (M2 / B3b).
    let local_timeout = timeout_secs_override.unwrap_or(config.timeout_secs);
    let cloud_timeout = timeout_secs_override.unwrap_or(DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS);

    if !policy.is_forbidden()
        && let Some(missing) = named_cloud_without_key(config)
    {
        return Err(missing.to_string());
    }

    // A person's cloud choice skips any local URL.
    let local_base_url = local_url_to_ask(config);

    if local_base_url.is_empty() && !cloud_ok {
        if policy.is_forbidden() {
            return Err(cloud_policy_forbidden_error(
                "no local model configured and cloud fallback denied",
            ));
        }
        return Err(NO_MODEL_CONFIGURED.to_string());
    }

    // 0747: with a local server to ask, this is the only request. Its failure
    // never continues to the cloud arms below.
    if !local_base_url.is_empty() {
        return complete_local(
            config,
            local_base_url,
            local_timeout,
            messages,
            options,
            first_byte_secs,
        );
    }

    // Defense in depth: never enter cloud arms under Forbidden.
    if policy.is_forbidden() {
        return Err(cloud_policy_forbidden_error(
            "cloud completion path blocked",
        ));
    }

    // Single sanitize pass before any cloud network call (RT-A1).
    let sanitized_messages = sanitize_messages_for_egress(messages);

    // 0160: collect each cloud attempt (label, error) for multi-cause exhaust.
    let mut cloud_attempts: Vec<(String, String)> = Vec::new();

    // 0614 D1: one resolved endpoint per arm. A refused arm (its credential
    // may not go to its destination) is reported and never contacted.
    let resolver = CredentialResolver::from_process();
    for (provider, label) in [
        (Provider::OllamaCloud, "Ollama Cloud fallback"),
        (Provider::OpenRouter, "OpenRouter fallback"),
    ] {
        match resolve_cloud_arm_with(provider, config, &resolver) {
            CloudArm::Absent => {}
            CloudArm::Refused(reason) => {
                tracing::debug!("{label} refused by the origin gate");
                cloud_attempts.push((label.to_string(), reason));
            }
            CloudArm::Ready(resolved) => {
                let endpoint = CompletionEndpoint {
                    label,
                    base_url: &resolved.url,
                    model: &resolved.model,
                    authorization: Some(format!("Bearer {}", resolved.key)),
                    provider: Some(provider),
                    credential: resolved.credential.clone(),
                };
                match complete_with_endpoint(
                    &endpoint,
                    cloud_timeout,
                    &sanitized_messages,
                    options,
                    first_byte_secs,
                    false, // cloud
                ) {
                    Ok(response) => {
                        return Ok(CompletionText {
                            provider,
                            ..response
                        });
                    }
                    Err(e) => {
                        tracing::debug!("{label} failed: {}", e);
                        let is_cq = fallback_error::classify_error(&e)
                            == fallback_error::ErrorClass::ContentQuality;
                        cloud_attempts.push((endpoint.label.to_string(), e));
                        // B4 soft: short-circuit cascade after content-quality fail
                        // (do not charge later providers for the same unusable pattern).
                        // Transport failures still cascade.
                        if is_cq {
                            return Err(format_full_report(None, &cloud_attempts));
                        }
                    }
                }
            }
        }
    }

    if let CloudArm::Ready(resolved) = resolve_cloud_arm_with(Provider::Gemini, config, &resolver) {
        // Same M2 budget as OR/OC: omit CLI → 15; explicit N → N.
        // Do not use default GeminiConfig (None → 120) or the old .max(300) floor.
        let machine_model = match egress::machine_answers() {
            Some(AnswersMode::Cloud {
                provider: Provider::Gemini,
                model,
            }) => model,
            _ => None,
        };
        let default_gemini = crate::config::model::GeminiConfig {
            fast_model: machine_model,
            api_key: Some(resolved.key),
            timeout_secs: Some(cloud_timeout),
            ..Default::default()
        };
        // Messages already sanitized above — pass through once (no double-mangle).
        match gemini_complete_unsanitized(&default_gemini, &sanitized_messages, options) {
            Ok(text) => {
                return Ok(CompletionText {
                    text,
                    stop_reason: None,
                    provider: Provider::Gemini,
                });
            }
            Err(e) => {
                tracing::debug!("Gemini fallback failed: {}", e);
                cloud_attempts.push(("Gemini fallback".to_string(), e));
                // Last arm — short-circuit not needed; exhaust below.
            }
        }
    }

    // With a backup, the one attempt's own error says whether to ask it.
    if egress::has_backup()
        && let [(_, only)] = cloud_attempts.as_slice()
    {
        return Err(only.clone());
    }

    if !cloud_attempts.is_empty() {
        // M2: multi-cause report always contains greppable `Cloud fallback exhausted`.
        Err(format_full_report(None, &cloud_attempts))
    } else {
        Err(NO_MODEL_CONFIGURED.to_string())
    }
}

pub(super) const NO_MODEL_CONFIGURED: &str =
    "Local model server is not configured. Choose what answers: ledgerful config models";

/// What to change for another address than `used`: the variable that holds it,
/// the project config when a variable is set but did not decide, else the
/// command that names the server of this machine.
pub(super) fn address_setting(used: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let same =
        |value: &str| value.trim().trim_end_matches('/') == used.trim().trim_end_matches('/');
    let set: Vec<(&str, String)> = [
        "LEDGERFUL_LOCAL_GENERATION_URL",
        "LEDGERFUL_LOCAL_MODEL_URL",
    ]
    .into_iter()
    .filter_map(|name| env(name).map(|value| (name, value)))
    .filter(|(_, value)| !value.trim().is_empty())
    .collect();
    if let Some((name, _)) = set.iter().find(|(_, value)| same(value)) {
        format!("the environment variable {name}")
    } else if set.is_empty() {
        "`ledgerful config models --answers local --url \"<address>\"`".to_string()
    } else {
        "the project config".to_string()
    }
}

/// The request to the local server. Every failure ends here.
fn complete_local(
    config: &LocalModelConfig,
    local_base_url: &str,
    local_timeout: u64,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    first_byte_secs: Option<u64>,
) -> Result<CompletionText, String> {
    let policy = CloudPolicy::from_env();
    // Local TCP precheck: min(30, effective). Delayed-accept cold routers
    // survive; connection refused on loopback stays OS-immediate (B2b/D5).
    let precheck = Duration::from_secs(local_tcp_budget_secs(local_timeout));
    // 0614: a refused local origin is never contacted.
    let local_target = egress::authorize(&ModelTarget::model(local_base_url, "Local model server"))
        .map_err(|refusal| explain_local_failure(config, refusal.to_string()))?;

    if !local_target.probe(precheck) {
        let unreachable = format!(
            "Local model server at {} is unreachable",
            egress::shown_origin(local_base_url)
        );
        if egress::has_backup() {
            return Err(unreachable);
        }
        if has_cloud_fallback(config) {
            return Err(explain_local_failure(config, unreachable));
        }
        // A machine set to local, with no cloud key, has nothing denied.
        if policy.is_forbidden()
            && (CloudPolicy::forbidden_cause() != Some(ForbiddenCause::Machine)
                || has_cloud_fallback_credentials(config))
        {
            return Err(cloud_policy_forbidden_error(&format!(
                "local model at {} unreachable; cloud fallback denied",
                egress::shown_origin(local_base_url)
            )));
        }
        return Err(format!(
            "{unreachable}. Start the server there, or change its address: {}.",
            address_setting(local_base_url, &|name| std::env::var(name).ok())
        ));
    }

    let endpoint = CompletionEndpoint::local(
        "Local model server",
        local_base_url,
        &config.generation_model,
    );
    complete_with_endpoint(
        &endpoint,
        local_timeout,
        messages,
        options,
        first_byte_secs,
        true, // is_local: explicit param, never label match (D7/L3)
    )
    .map_err(|error| {
        if egress::has_backup() {
            error
        } else if policy.is_forbidden() && has_cloud_fallback_credentials(config) {
            cloud_policy_forbidden_error(&format!(
                "local completion failed ({error}); cloud fallback denied"
            ))
        } else {
            explain_local_failure(config, error)
        }
    })
}

/// Why a loopback-only draft was not produced (0614 D3). `Display` is the
/// short reason shown in the commit-msg hook's fallback line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftSkip {
    /// `LEDGERFUL_NO_NETWORK` is truthy.
    Offline,
    /// The local model URL is not a verified loopback destination.
    NotLoopback,
    /// The URL is loopback but not plain `http://` (TLS on loopback adds no
    /// protection and its handshake cannot share the one absolute deadline).
    NotPlainHttp,
    /// The configured URL or the whole request is over its size bound.
    RequestTooLarge,
    /// No local model URL is configured.
    NotConfigured,
    /// The draft budget elapsed (send, headers or body).
    TimedOut,
    /// The local model could not be reached, or answered with an error, a
    /// redirect or an unusable reply.
    ModelError(String),
}

impl std::fmt::Display for DraftSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DraftSkip::Offline => f.write_str(MODEL_NETWORK_DISABLED_MSG.trim_end_matches('.')),
            DraftSkip::NotLoopback => f.write_str("local model URL is not loopback"),
            DraftSkip::NotPlainHttp => f.write_str("local model URL is not plain http on loopback"),
            DraftSkip::RequestTooLarge => f.write_str("draft request too large"),
            DraftSkip::NotConfigured => f.write_str("no local model configured"),
            DraftSkip::TimedOut => f.write_str("timed out"),
            DraftSkip::ModelError(message) => f.write_str(message),
        }
    }
}

impl From<egress::LoopbackRefusal> for DraftSkip {
    fn from(refusal: egress::LoopbackRefusal) -> Self {
        match refusal {
            egress::LoopbackRefusal::Offline => DraftSkip::Offline,
            egress::LoopbackRefusal::NotLoopback => DraftSkip::NotLoopback,
            egress::LoopbackRefusal::NotPlainHttp => DraftSkip::NotPlainHttp,
        }
    }
}

/// A local model URL that passed loopback verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackTarget {
    url: String,
}

impl LoopbackTarget {
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Accept `url` only as a plain `http://` URL without userinfo whose host is
/// `127.0.0.0/8`, `::1` or `localhost` (ASCII case-insensitive, no trailing
/// dot). Never resolves a name.
pub fn verified_loopback_target(url: &str) -> Result<LoopbackTarget, DraftSkip> {
    egress::verified_loopback_url(url)?;
    Ok(LoopbackTarget {
        url: url.trim().to_string(),
    })
}

/// Checks that decide, without any network, whether a loopback-only draft
/// may be attempted: offline flag, configured URL, loopback URL, URL length.
pub fn loopback_draft_preflight(config: &LocalModelConfig) -> Result<LoopbackTarget, DraftSkip> {
    if egress::check_offline().is_err() {
        return Err(DraftSkip::Offline);
    }
    // A local URL under a cloud default is its backup, not the drafting model.
    if matches!(egress::machine_answers(), Some(AnswersMode::Cloud { .. })) {
        return Err(DraftSkip::NotConfigured);
    }
    let url = config.generation_url.as_deref().unwrap_or(&config.base_url);
    if url.trim().is_empty() {
        return Err(DraftSkip::NotConfigured);
    }
    let target = verified_loopback_target(url)?;
    if target.url().len() > LOOPBACK_MAX_URL_BYTES {
        return Err(DraftSkip::RequestTooLarge);
    }
    Ok(target)
}

/// Largest configured local model URL the hook will draft against.
pub const LOOPBACK_MAX_URL_BYTES: usize = 2 * 1024;

/// Largest whole request (request line + headers + JSON body) the hook sends
/// to a loopback model, checked before connecting.
///
/// Assumption: the default loopback TCP buffers hold at least 64 KiB between
/// the sender's send buffer and the peer's kernel receive buffer (Windows
/// reports a 64 KiB default send buffer; Linux defaults give more), so a
/// request of at most 32 KiB is accepted by the kernel without blocking even
/// when the peer never reads. The write therefore cannot outlast the deadline;
/// ureq's deadline-derived socket write timeout is a second bound.
pub const LOOPBACK_MAX_REQUEST_BYTES: usize = 32 * 1024;

/// Fixed allowance for the request headers ureq writes (Host, User-Agent,
/// Accept, Content-Type, Content-Length, ...). Generous: the real headers for
/// a loopback host are a few hundred bytes.
const LOOPBACK_REQUEST_HEADER_ALLOWANCE: usize = 1024;

/// Bytes ureq writes for a POST of `body_len` bytes to `target_url`: request
/// line from the normalized path and query (as ureq writes it), the fixed
/// header allowance, and the body. `None` when the URL does not parse.
fn loopback_request_bytes(target_url: &str, body_len: usize) -> Option<usize> {
    let parsed = url::Url::parse(target_url).ok()?;
    // ureq writes `?query` only for a non-empty query.
    let query = parsed
        .query()
        .filter(|q| !q.is_empty())
        .map_or(0, |q| q.len() + 1);
    let request_line = "POST ".len() + parsed.path().len() + query + " HTTP/1.1\r\n".len();
    request_line
        .checked_add(LOOPBACK_REQUEST_HEADER_ALLOWANCE)?
        .checked_add(body_len)
}

/// Largest reply body read from a loopback model.
const LOOPBACK_MAX_REPLY_BYTES: u64 = 1024 * 1024;

/// Loopback-only completion for the commit-msg hook's intent draft (0614 D3).
///
/// Runs on the caller's thread (no worker that could outlive a fallback) and
/// never enters the cloud cascade: only the configured local URL, and only
/// when it is a verified plain-http loopback destination. One agent is built
/// right before the single send with a static loopback resolver (no DNS), no
/// redirects, no proxy, and `budget` (minus time already spent) as the overall
/// timeout, so connect, request write, headers and body share one absolute
/// deadline. Connecting takes at most `egress::LOOPBACK_CONNECT_LIMIT` of it.
/// No 503 retry; any 3xx is refused.
///
/// Errors are typed end to end and carry fixed reasons only: no URL, response
/// body or model reply ever reaches the reason, and the transport runs with
/// logging suppressed because ureq's own debug log prints the request URL.
/// The configured URL (2 KiB) and the whole request (32 KiB: request line,
/// header allowance and body) are bounded before any connection.
pub fn complete_loopback_only(
    config: &LocalModelConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    budget: Duration,
) -> Result<String, DraftSkip> {
    let start = Instant::now();
    let local = loopback_draft_preflight(config)?;
    let url = local.url();
    let authorized = egress::authorize_loopback(url)?;
    let target = completion_target(url);
    let endpoint = CompletionEndpoint {
        label: "Local model server",
        base_url: url,
        model: &config.generation_model,
        authorization: None,
        provider: None,
        credential: egress::EgressCredential::None,
    };
    let body = serde_json::to_vec(&build_endpoint_body(&endpoint, messages, options, &target))
        .map_err(|_| DraftSkip::ModelError("draft request could not be built".to_string()))?;
    match loopback_request_bytes(&target.url, body.len()) {
        Some(total) if total <= LOOPBACK_MAX_REQUEST_BYTES => {}
        _ => return Err(DraftSkip::RequestTooLarge),
    }

    let remaining = budget.saturating_sub(start.elapsed());
    if remaining.is_zero() {
        return Err(DraftSkip::TimedOut);
    }
    let agent = authorized.loopback_deadline_agent(remaining);
    // Thread-scoped: only this thread's events are dropped, and the previous
    // dispatcher is restored on return or unwind.
    let reply = tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
        send_loopback_request(&agent, &target.url, &body, start, budget)
    })?;
    parse_loopback_reply(&reply, target.kind)
}

/// One POST with the deadline agent; reads the whole reply under the same
/// deadline. Fixed-reason errors; timeouts (io `TimedOut`/`WouldBlock`, or the
/// budget spent) are [`DraftSkip::TimedOut`], except that a failed connection
/// is "not reachable".
fn send_loopback_request(
    agent: &ureq::Agent,
    url: &str,
    body: &[u8],
    start: Instant,
    budget: Duration,
) -> Result<Vec<u8>, DraftSkip> {
    use std::io::Read;
    let spent = || start.elapsed() >= budget;
    let is_timeout_kind = |kind: std::io::ErrorKind| {
        matches!(
            kind,
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        )
    };
    let response = match agent
        .post(url)
        .set("Content-Type", "application/json")
        .send_bytes(body)
    {
        Ok(response) => response,
        Err(ureq::Error::Status(_, _)) if spent() => return Err(DraftSkip::TimedOut),
        Err(ureq::Error::Status(code, _)) => {
            return Err(DraftSkip::ModelError(format!(
                "local model returned HTTP {code}"
            )));
        }
        Err(ureq::Error::Transport(transport)) => {
            // No connection within its own limit: treat the model as absent.
            let connect_failed = transport.kind() == ureq::ErrorKind::ConnectionFailed;
            if !connect_failed
                && (transport_io_kind(&transport).is_some_and(is_timeout_kind) || spent())
            {
                return Err(DraftSkip::TimedOut);
            }
            return Err(DraftSkip::ModelError(
                "local model not reachable".to_string(),
            ));
        }
    };
    let status = response.status();
    if (300..400).contains(&status) {
        return Err(DraftSkip::ModelError("redirect refused".to_string()));
    }
    if !(200..300).contains(&status) {
        return Err(DraftSkip::ModelError(format!(
            "local model returned HTTP {status}"
        )));
    }
    let mut reply = Vec::new();
    response
        .into_reader()
        .take(LOOPBACK_MAX_REPLY_BYTES)
        .read_to_end(&mut reply)
        .map_err(|error| {
            if is_timeout_kind(error.kind()) || spent() {
                DraftSkip::TimedOut
            } else {
                DraftSkip::ModelError("local model reply could not be read".to_string())
            }
        })?;
    Ok(reply)
}

/// Extract the answer text from a loopback reply; fixed reasons only.
fn parse_loopback_reply(reply: &[u8], kind: EndpointKind) -> Result<String, DraftSkip> {
    let unusable = || DraftSkip::ModelError("local model reply was not usable".to_string());
    let (content, reasoning) = match kind {
        EndpointKind::OllamaNative => {
            let parsed: ollama::OllamaChatResponse =
                serde_json::from_slice(reply).map_err(|_| unusable())?;
            (parsed.message.content, parsed.message.thinking)
        }
        EndpointKind::OpenAICompatible => {
            let parsed: openai::CompletionResponse =
                serde_json::from_slice(reply).map_err(|_| unusable())?;
            let choice = parsed.choices.into_iter().next().ok_or_else(unusable)?;
            (choice.message.content, choice.message.reasoning)
        }
    };
    completion_text::resolve_completion_text(&content, reasoning.as_deref()).map_err(|_| unusable())
}

/// First-byte timeout wrapper for `complete` (Track 0017).
///
/// Bounds only the time to receive response headers (first byte). Once the
/// server begins responding, the normal generous `complete` read timeout
/// covers the rest of the (potentially slow) body generation/parsing. This
/// prevents stalling for the full generation timeout when a server accepts
/// the TCP connection but never sends headers, while still allowing slow-but-
/// healthy completions to finish.
///
/// Defaults to 15 seconds for the first-byte budget.
pub fn complete_with_first_byte_timeout(
    config: &LocalModelConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    timeout_secs_override: Option<u64>,
    first_byte_secs: Option<u64>,
) -> Result<String, String> {
    default_then_backup(|| {
        complete_with_options(
            config,
            messages,
            options,
            timeout_secs_override,
            first_byte_secs.or(Some(15)),
        )
    })
    .map(|output| output.text)
}

/// Returns true if the error string indicates a first-byte timeout.
pub fn is_first_byte_timeout_error(err: &str) -> bool {
    err.to_lowercase().contains("first byte timeout")
}

/// Hard-deadline wrapper for `complete` (Track TA15 / 0160 M4).
///
/// Spawns the HTTP call in a thread and uses `recv_timeout` to enforce a
/// hard deadline that covers the ENTIRE request lifecycle (DNS, connect,
/// TLS handshake, read). The inner ureq timeouts fire first when possible,
/// giving a more specific error.
///
/// **Deadline formula** (see [`hard_deadline_secs`]):
/// - Cloud in reach (no local server to ask):
///   `primary + (configured_cloud_arm_count * cloud_timeout) + HARD_DEADLINE_BUFFER_SECS`
/// - Otherwise: `primary + HARD_DEADLINE_BUFFER_SECS`
///
/// Sizing lets a normal cloud cascade finish and return a multi-cause
/// report instead of discarding in-flight work as opaque hard-timeout-only.
///
/// `timeout_secs` semantics match [`complete`]: `Some(n)` is an explicit
/// budget for all arms; `None` uses config for Local and
/// [`DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS`] for cloud arms (M2).
///
/// Known limitation: if ureq hangs at the DNS resolution level, the spawned
/// thread cannot be forcefully killed in Rust. The thread leaks until the
/// DNS query times out at the OS level (typically 15-30s). This is acceptable
/// for CLI invocations because the process exits after `ask` returns. For
/// daemon mode, a future track should migrate to async `reqwest`.
pub fn complete_with_hard_deadline(
    config: &LocalModelConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    timeout_secs: Option<u64>,
) -> Result<CompletionText, String> {
    // Each model gets its own deadline: a slow default leaves the backup's whole.
    default_then_backup(|| complete_attempt(config, messages, options, timeout_secs))
}

/// [`complete_with_hard_deadline`] for one model: no backup is asked.
pub(crate) fn complete_attempt(
    config: &LocalModelConfig,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    timeout_secs: Option<u64>,
) -> Result<CompletionText, String> {
    let primary_timeout = timeout_secs.unwrap_or(config.timeout_secs);
    let deadline_secs = hard_deadline_secs(config, timeout_secs);
    let deadline = Duration::from_secs(deadline_secs);
    // Policy-aware: Forbidden + credentials must not claim an unfinished cascade.
    let cloud_possible = cloud_in_reach(config);

    let (tx, rx) = std::sync::mpsc::channel();
    let config_clone = config.clone();
    let messages_clone: Vec<ChatMessage> = messages.to_vec();
    let options_clone = options.clone();

    // Pass Option through so cloud fallback stays short when CLI omitted (M2).
    let only = egress::answers_override();
    std::thread::spawn(move || {
        let _only = only.map(egress::override_answers);
        let result = complete_with_options(
            &config_clone,
            &messages_clone,
            &options_clone,
            timeout_secs,
            None,
        );
        let _ = tx.send(result);
    });

    match rx.recv_timeout(deadline) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            if cloud_possible {
                // M4: multi-cause-aware hard-timeout — never sole opaque hard-timeout
                // when a cascade was possible. No local attempt is part of it.
                Err(format!(
                    "Hard timeout: request did not complete within {deadline_secs}s \
(cloud cascade unfinished; primary budget {primary_timeout}s). \
Raise `--timeout`, or disable cloud answers \
(`ledgerful config models`, or LEDGERFUL_CLOUD_POLICY=forbidden)."
                ))
            } else {
                Err(explain_local_failure(
                    config,
                    format!("Hard timeout: request did not complete within {primary_timeout}s"),
                ))
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(format!(
            "Provider thread panicked during request (timeout: {primary_timeout}s)"
        )),
    }
}

/// Sanitize every chat message body for cloud egress (single pass).
fn sanitize_messages_for_egress(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    messages
        .iter()
        .map(|m| ChatMessage {
            role: m.role.clone(),
            content: crate::gemini::sanitize::sanitize_for_egress(&m.content).sanitized,
        })
        .collect()
}

fn complete_with_endpoint(
    endpoint: &CompletionEndpoint<'_>,
    timeout_secs: u64,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    first_byte_secs: Option<u64>,
    is_local: bool,
) -> Result<CompletionText, String> {
    let target = completion_target(endpoint.base_url);

    // Check for known problematic base URL shapes
    if let Some(warning) = check_base_url_warnings(endpoint.base_url, target.kind) {
        return Err(warning);
    }

    let body = build_endpoint_body(endpoint, messages, options, &target);

    tracing::debug!(
        "Using completion origin: {} (kind={:?})",
        egress::shown_origin(&target.url),
        target.kind
    );

    if let Some(fb_secs) = first_byte_secs {
        return complete_endpoint_with_first_byte(
            endpoint,
            &target,
            &body,
            timeout_secs,
            fb_secs,
            is_local,
        );
    }

    let response = send_endpoint_request(endpoint, &target, &body, timeout_secs, is_local)?;
    parse_endpoint_response(response, endpoint, &target)
}

fn build_endpoint_body(
    endpoint: &CompletionEndpoint<'_>,
    messages: &[ChatMessage],
    options: &CompletionOptions,
    target: &EndpointTarget,
) -> serde_json::Value {
    match target.kind {
        EndpointKind::OllamaNative => {
            serde_json::json!({
                "model": endpoint.model,
                "messages": messages,
                "stream": false,
                "options": {
                    "num_predict": ollama_native_num_predict(options.max_tokens),
                    "temperature": options.temperature,
                },
            })
        }
        EndpointKind::OpenAICompatible => {
            serde_json::json!({
                "model": endpoint.model,
                "messages": messages,
                "max_tokens": options.max_tokens,
                "temperature": options.temperature,
                "stream": false,
            })
        }
    }
}

fn send_endpoint_request(
    endpoint: &CompletionEndpoint<'_>,
    target: &EndpointTarget,
    body: &serde_json::Value,
    timeout_secs: u64,
    is_local: bool,
) -> Result<ureq::Response, String> {
    // Local: min(30, effective); cloud: 5s. Explicit is_local param — never
    // match on endpoint.label (D7/L3).
    let connect_secs = connect_timeout_secs(is_local, timeout_secs);
    let agent = egress::authorize(&ModelTarget {
        url: endpoint.base_url,
        label: endpoint.label,
        provider: endpoint.provider,
        credential: &endpoint.credential,
    })
    .map_err(|refusal| refusal.to_string())?
    .agent(ModelTimeouts {
        connect: Some(Duration::from_secs(connect_secs)),
        read: Some(Duration::from_secs(timeout_secs)),
        write: Some(Duration::from_secs(30)),
    });
    let mut retry = false;

    loop {
        let mut request = agent
            .post(&target.url)
            .set("Content-Type", "application/json");
        if let Some(value) = &endpoint.authorization {
            request = request.set("Authorization", value);
        }

        match request.send_json_quiet(body) {
            Ok(resp) => {
                // 0614 P6: model POSTs follow no redirect (agents use redirects(0)).
                egress::refuse_redirect(endpoint.label, resp.status())?;
                return Ok(resp);
            }
            Err(ureq::Error::Status(503, _response)) if !retry => {
                std::thread::sleep(Duration::from_secs(2));
                retry = true;
                continue;
            }
            Err(ureq::Error::Status(503, response)) => {
                let body_text = response.into_string().unwrap_or_default();
                return Err(format!(
                    "{} returned 503: {}",
                    endpoint.label,
                    body_text.chars().take(200).collect::<String>()
                ));
            }
            Err(ureq::Error::Status(429, _)) => {
                return Err(format!(
                    "{} rate limited. Wait a moment or check your quota/credits.",
                    endpoint.label
                ));
            }
            Err(ureq::Error::Status(code, response)) => {
                let body_text = response.into_string().unwrap_or_default();
                return Err(format!(
                    "{} returned {code}: {}",
                    endpoint.label,
                    body_text.chars().take(200).collect::<String>()
                ));
            }
            Err(ureq::Error::Transport(inner)) => {
                if transport_is_timeout(&inner)
                    || inner
                        .to_string()
                        .to_lowercase()
                        .contains("first byte timeout")
                {
                    return Err(format!(
                        "{} timed out after {}s",
                        endpoint.label, timeout_secs
                    ));
                }
                return Err(format!(
                    "{} not reachable at {} \u{2014} {}",
                    endpoint.label,
                    egress::shown_origin(endpoint.base_url),
                    egress::transport_reason(&inner)
                ));
            }
        }
    }
}

fn completion_text_from_parts(
    label: &str,
    content: &str,
    reasoning: Option<&str>,
    stop_reason: Option<String>,
) -> Result<CompletionText, String> {
    let text = apply_completion_text(label, content, reasoning)?;
    // The cloud arms name their own provider on top of this.
    Ok(CompletionText {
        text,
        stop_reason,
        provider: Provider::Local,
    })
}

/// Reads a reply. One that breaks off or is not JSON fails to parse; complete
/// JSON of another shape is unexpected: something did answer, so it must not
/// send the question to a backup (0751).
fn read_reply<T: serde::de::DeserializeOwned>(
    response: ureq::Response,
    what: &str,
) -> Result<T, String> {
    let value: serde_json::Value = response
        .into_json()
        .map_err(|e| format!("Failed to parse {what}: {e}"))?;
    // OpenRouter reports a provider's failure as HTTP 200 with `error` and no
    // answer. Its code counts like an HTTP status.
    if value.get("choices").is_none()
        && value.get("message").is_none()
        && let Some(code) = value["error"]["code"].as_u64()
    {
        let message = value["error"]["message"].as_str().unwrap_or("no message");
        let message: String = message.chars().take(200).collect();
        return Err(format!("Reply carried error {code}: {message}"));
    }
    serde_json::from_value(value).map_err(|e| format!("Unexpected {what}: {e}"))
}

fn parse_endpoint_response(
    response: ureq::Response,
    endpoint: &CompletionEndpoint<'_>,
    target: &EndpointTarget,
) -> Result<CompletionText, String> {
    match target.kind {
        EndpointKind::OllamaNative => {
            let parsed: ollama::OllamaChatResponse =
                read_reply(response, "Ollama native response")?;
            completion_text_from_parts(
                endpoint.label,
                &parsed.message.content,
                parsed.message.thinking.as_deref(),
                parsed.done_reason,
            )
        }
        EndpointKind::OpenAICompatible => {
            let parsed: openai::CompletionResponse = read_reply(response, "completion response")?;
            let choice = parsed
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| "No completion choices returned".to_string())?;
            completion_text_from_parts(
                endpoint.label,
                &choice.message.content,
                choice.message.reasoning.as_deref(),
                choice.finish_reason,
            )
        }
    }
}

/// Shared content/reasoning resolution for OpenAI-compatible and Ollama-native arms.
/// Strips think tags, extracts markers from reasoning, never promotes raw CoT (0159).
fn apply_completion_text(
    label: &str,
    content: &str,
    reasoning: Option<&str>,
) -> Result<String, String> {
    let reasoning_chars = reasoning.map(|r| r.chars().count()).unwrap_or(0);
    match completion_text::resolve_completion_text(content, reasoning) {
        Ok(text) => {
            if content.trim().is_empty() && reasoning_chars > 0 {
                tracing::debug!(
                    endpoint = %label,
                    reasoning_chars,
                    answer_chars = text.chars().count(),
                    "extracted product answer from reasoning after empty content"
                );
            }
            Ok(text)
        }
        Err(err) => {
            if let completion_text::CompletionTextError::ReasoningOnly { chars } = &err {
                tracing::warn!(
                    endpoint = %label,
                    reasoning_chars = *chars,
                    "completion returned thinking-only response (no extractable answer)"
                );
            }
            Err(completion_text::format_completion_text_error(label, err))
        }
    }
}

/// First-byte timeout wrapper for a single endpoint call.
///
/// The full HTTP call (headers + body read) runs in a dedicated worker thread
/// so that all ureq/agent state stays in one thread and the response stream is
/// never moved across thread boundaries. A short `recv_timeout` guards the
/// header phase; once headers arrive the caller waits for the body parse with
/// the normal read timeout. This keeps the first-byte deadline scoped to the
/// time until the server begins the HTTP response, while still allowing slow
/// body generation to finish under the generous read timeout.
fn complete_endpoint_with_first_byte(
    endpoint: &CompletionEndpoint<'_>,
    target: &EndpointTarget,
    body: &serde_json::Value,
    timeout_secs: u64,
    first_byte_secs: u64,
    is_local: bool,
) -> Result<CompletionText, String> {
    let (headers_tx, headers_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let (result_tx, result_rx) = std::sync::mpsc::channel::<Result<CompletionText, String>>();

    // Capture owned data for the worker thread.
    let endpoint_owned = CompletionEndpointOwned {
        label: endpoint.label.to_string(),
        base_url: endpoint.base_url.to_string(),
        model: endpoint.model.to_string(),
        authorization: endpoint.authorization.clone(),
        provider: endpoint.provider,
        credential: endpoint.credential.clone(),
    };
    let target = target.clone();
    let body = body.clone();

    std::thread::spawn(move || {
        match send_endpoint_request_owned(&endpoint_owned, &target, &body, timeout_secs, is_local) {
            Ok(response) => {
                let headers_ok = headers_tx.send(Ok(())).is_ok();
                if headers_ok {
                    let parse_result =
                        parse_endpoint_response_owned(response, &endpoint_owned, &target);
                    let _ = result_tx.send(parse_result);
                }
            }
            Err(err) => {
                let _ = headers_tx.send(Err(err.clone()));
                let _ = result_tx.send(Err(err));
            }
        }
    });

    match headers_rx.recv_timeout(Duration::from_secs(first_byte_secs)) {
        Ok(Ok(())) => match result_rx.recv_timeout(Duration::from_secs(timeout_secs)) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "{} timed out after {}s",
                endpoint.label, timeout_secs
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(format!(
                "{} provider thread panicked during response parsing",
                endpoint.label
            )),
        },
        Ok(Err(err)) => Err(err),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "First byte timeout: model did not begin responding within {}s",
            first_byte_secs
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(format!(
            "{} provider thread panicked during request",
            endpoint.label
        )),
    }
}

#[derive(Clone)]
struct CompletionEndpointOwned {
    label: String,
    base_url: String,
    #[allow(dead_code)]
    model: String,
    authorization: Option<String>,
    provider: Option<Provider>,
    credential: egress::EgressCredential,
}

fn send_endpoint_request_owned(
    endpoint: &CompletionEndpointOwned,
    target: &EndpointTarget,
    body: &serde_json::Value,
    timeout_secs: u64,
    is_local: bool,
) -> Result<ureq::Response, String> {
    // Local: min(30, effective); cloud: 5s. Explicit is_local param (D7/L3).
    let connect_secs = connect_timeout_secs(is_local, timeout_secs);
    let agent = egress::authorize(&ModelTarget {
        url: &endpoint.base_url,
        label: &endpoint.label,
        provider: endpoint.provider,
        credential: &endpoint.credential,
    })
    .map_err(|refusal| refusal.to_string())?
    .agent(ModelTimeouts {
        connect: Some(Duration::from_secs(connect_secs)),
        read: Some(Duration::from_secs(timeout_secs)),
        write: Some(Duration::from_secs(30)),
    });

    let mut retry = false;

    loop {
        let mut request = agent
            .post(&target.url)
            .set("Content-Type", "application/json");
        if let Some(value) = &endpoint.authorization {
            request = request.set("Authorization", value);
        }

        match request.send_json_quiet(body) {
            Ok(resp) => {
                // 0614 P6: model POSTs follow no redirect (agents use redirects(0)).
                egress::refuse_redirect(&endpoint.label, resp.status())?;
                return Ok(resp);
            }
            Err(ureq::Error::Status(503, _response)) if !retry => {
                std::thread::sleep(Duration::from_secs(2));
                retry = true;
                continue;
            }
            Err(ureq::Error::Status(503, response)) => {
                let body_text = response.into_string().unwrap_or_default();
                return Err(format!(
                    "{} returned 503: {}",
                    endpoint.label,
                    body_text.chars().take(200).collect::<String>()
                ));
            }
            Err(ureq::Error::Status(429, _)) => {
                return Err(format!(
                    "{} rate limited. Wait a moment or check your quota/credits.",
                    endpoint.label
                ));
            }
            Err(ureq::Error::Status(code, response)) => {
                let body_text = response.into_string().unwrap_or_default();
                return Err(format!(
                    "{} returned {code}: {}",
                    endpoint.label,
                    body_text.chars().take(200).collect::<String>()
                ));
            }
            Err(ureq::Error::Transport(inner)) => {
                if transport_is_timeout(&inner)
                    || inner
                        .to_string()
                        .to_lowercase()
                        .contains("first byte timeout")
                {
                    return Err(format!(
                        "{} timed out after {}s",
                        endpoint.label, timeout_secs
                    ));
                }
                return Err(format!(
                    "{} not reachable at {} \u{2014} {}",
                    endpoint.label,
                    egress::shown_origin(&endpoint.base_url),
                    egress::transport_reason(&inner)
                ));
            }
        }
    }
}

fn parse_endpoint_response_owned(
    response: ureq::Response,
    endpoint: &CompletionEndpointOwned,
    target: &EndpointTarget,
) -> Result<CompletionText, String> {
    match target.kind {
        EndpointKind::OllamaNative => {
            let parsed: ollama::OllamaChatResponse =
                read_reply(response, "Ollama native response")?;
            completion_text_from_parts(
                &endpoint.label,
                &parsed.message.content,
                parsed.message.thinking.as_deref(),
                parsed.done_reason,
            )
        }
        EndpointKind::OpenAICompatible => {
            let parsed: openai::CompletionResponse = read_reply(response, "completion response")?;
            let choice = parsed
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| "No completion choices returned".to_string())?;
            completion_text_from_parts(
                &endpoint.label,
                &choice.message.content,
                choice.message.reasoning.as_deref(),
                choice.finish_reason,
            )
        }
    }
}

#[cfg(test)]
mod length_stop_parse_tests {
    use super::{
        build_endpoint_body, completion_text_from_parts, is_length_stop, ollama_native_num_predict,
    };
    use crate::local_model::client::types::{
        ChatMessage, CompletionEndpoint, CompletionOptions, EndpointKind, EndpointTarget,
    };

    #[test]
    fn is_length_stop_matches_length_only() {
        assert!(is_length_stop(Some("length")));
        assert!(is_length_stop(Some("LENGTH")));
        assert!(!is_length_stop(Some("max_tokens")));
        assert!(!is_length_stop(None));
    }

    #[test]
    fn ask_length_stop_both_parsers_share_helper() {
        let src = include_str!("complete.rs");
        let borrowed = fn_body(src, "parse_endpoint_response");
        let owned = fn_body(src, "parse_endpoint_response_owned");
        assert!(borrowed.contains("completion_text_from_parts("));
        assert!(owned.contains("completion_text_from_parts("));
        assert!(!borrowed.contains("apply_completion_text("));
        assert!(!owned.contains("apply_completion_text("));
    }

    #[test]
    fn ask_length_stop_parts_keep_reason_and_text() {
        let got =
            completion_text_from_parts("local", "abc", None, Some("length".to_string())).unwrap();
        assert_eq!(got.text, "abc");
        assert_eq!(got.stop_reason.as_deref(), Some("length"));
        assert!(is_length_stop(got.stop_reason.as_deref()));
    }

    #[test]
    #[serial_test::serial(env)]
    fn ask_length_stop_body_sends_1024() {
        let options = CompletionOptions {
            max_tokens: 1024,
            ..CompletionOptions::default()
        };
        let messages = [ChatMessage {
            role: "user".to_string(),
            content: "q".to_string(),
        }];
        let endpoint = CompletionEndpoint::local("local", "http://127.0.0.1:9", "m");
        let ollama = build_endpoint_body(
            &endpoint,
            &messages,
            &options,
            &EndpointTarget {
                kind: EndpointKind::OllamaNative,
                url: "http://127.0.0.1:9/api/chat".to_string(),
            },
        );
        assert_eq!(ollama["options"]["num_predict"], 1024);
        assert_eq!(ollama_native_num_predict(1024), 1024);
        let openai = build_endpoint_body(
            &endpoint,
            &messages,
            &options,
            &EndpointTarget {
                kind: EndpointKind::OpenAICompatible,
                url: "http://127.0.0.1:9/v1/chat/completions".to_string(),
            },
        );
        assert_eq!(openai["max_tokens"], 1024);
    }

    fn fn_body<'a>(src: &'a str, name: &str) -> &'a str {
        let marker = format!("fn {name}(");
        let start = src
            .find(&marker)
            .unwrap_or_else(|| panic!("missing {name}"));
        let after = &src[start..];
        let rest = &after[marker.len()..];
        let fn_at = rest.find("\nfn ");
        let cfg_at = rest.find("\n#[cfg");
        let cut = match (fn_at, cfg_at) {
            (Some(fn_index), Some(cfg_index)) => fn_index.min(cfg_index),
            (Some(fn_index), None) => fn_index,
            (None, Some(cfg_index)) => cfg_index,
            (None, None) => rest.len(),
        };
        &after[..marker.len() + cut]
    }
}
