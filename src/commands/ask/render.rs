use crate::config::model::Config;
use crate::gemini::modes::GeminiMode;
use crate::gemini::wrapper::run_query;
use crate::local_model::pruner;
use miette::Result;
use owo_colors::{OwoColorize, Stream, Style};

/// TA14: Execute ask with a provider priority fallback chain.
/// Tries each provider in order with per-provider timeout. Degradable
/// errors trigger fallback to the next provider. If all providers fail,
/// degrades to context-only output (R4).
///
/// `cli_timeout` is the raw CLI `--timeout` Option. Per-entry
/// `timeout_secs` and backend-aware resolve apply when CLI is omitted (0158).
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_ask_with_providers(
    config: &Config,
    base_system_prompt: &str,
    user_prompt: &str,
    relevant_chunks: &[pruner::RankedChunk],
    cli_timeout: Option<u64>,
    mode: GeminiMode,
    latest_packet: &crate::impact::packet::ImpactPacket,
    adaptive_mode: crate::local_model::context::AdaptiveMode,
    truncated: bool,
    entries: &[crate::config::model::ProviderEntry],
    evidence: &crate::commands::ask::gather::EvidenceCounts,
    gather_ms: u128,
) -> Result<()> {
    use crate::commands::ask::{AskTimeoutKind, complete_timeout_override, resolve_ask_timeout};
    use crate::config::model::Provider;

    for entry in entries {
        // An empty model means the default of the service.
        let entry = &crate::config::model::ProviderEntry {
            model: entry.model.clone().filter(|m| !m.trim().is_empty()),
            ..entry.clone()
        };
        let provider_name = entry.backend.display_name();
        let kind = AskTimeoutKind::from_provider(entry.backend);
        // D1: CLI always wins; else entry.timeout_secs; else backend-aware resolve.
        let provider_timeout = match cli_timeout {
            Some(n) => n,
            None => entry
                .timeout_secs
                .unwrap_or_else(|| resolve_ask_timeout(None, kind, config)),
        };

        match entry.backend {
            Provider::Local | Provider::OllamaCloud | Provider::OpenRouter => {
                // Cloud egress is sanitized once inside `complete_with_options` (RT-A1,
                // 0534) before any Ollama Cloud / OpenRouter / Gemini-fallback call. The
                // Local arm stays raw by design (local-first). Do not sanitize again here.
                // Apply per-provider overrides from ProviderEntry (TA14 R1)
                let mut provider_config = config.local_model.clone();
                if let Some(ref model) = entry.model {
                    provider_config.generation_model = model.clone();
                }
                if let Some(base_url) = entry.base_url.as_ref().filter(|u| !u.trim().is_empty()) {
                    // For OllamaCloud, override ollama_cloud_url; for Local, override base_url
                    match entry.backend {
                        Provider::OllamaCloud => {
                            // 0614 D1: the egress origin gate decides whether
                            // a key may go to this URL (built-in origin for a
                            // provider key, the paired origin for the
                            // dedicated endpoint key).
                            provider_config.ollama_cloud_url = Some(base_url.clone());
                        }
                        Provider::Local => {
                            // 0614 M-03: the entry URL is the destination; an
                            // inherited generation_url must not win over it.
                            provider_config.base_url = base_url.clone();
                            provider_config.generation_url = None;
                        }
                        Provider::OpenRouter => {
                            // OpenRouter uses its own base_url in the fallback chain
                        }
                        _ => {}
                    }
                }
                // 0614 D1: `api_key_env` may name only the Ollama key variables
                // (resolved through the credential resolver: process env, then
                // the repository-root .env) or the dedicated endpoint key (used
                // by the cloud arm itself). Any other name is ignored with a
                // warning that names the entry, never a value.
                if entry.backend == Provider::OllamaCloud
                    && let Some(ref key_env) = entry.api_key_env
                {
                    apply_ollama_api_key_env(&mut provider_config, key_env);
                }
                // For OllamaCloud, apply model override to ollama_cloud_model
                if entry.backend == Provider::OllamaCloud
                    && let Some(ref model) = entry.model
                {
                    provider_config.ollama_cloud_model = Some(model.clone());
                }

                // Per-entry timeout on Local primary when CLI omitted: set on
                // config so complete uses it for local while cloud fallback
                // stays at DEFAULT_CLOUD_FALLBACK (M2) when override is None.
                if cli_timeout.is_none()
                    && entry.backend == Provider::Local
                    && let Some(t) = entry.timeout_secs
                {
                    provider_config.timeout_secs = t;
                }

                // 0773: an entry asks the service it names and no other. The
                // completion call would take any cloud key it finds.
                let free = crate::local_model::egress::machine_answers().is_none();
                if free
                    && entry.backend == Provider::Local
                    && !crate::local_model::CloudPolicy::from_env().is_forbidden()
                    && crate::local_model::client::configured_local_url(&provider_config).is_empty()
                {
                    eprintln!(
                        "{}",
                        "The project's provider list names a local model, but none is set up. Name one with `ledgerful config models`."
                            .if_supports_color(Stream::Stderr, |s| s.yellow())
                    );
                    continue;
                }
                let _only = (free && entry.backend != Provider::Local).then(|| {
                    crate::local_model::egress::override_answers(
                        crate::config::machine::AnswersMode::Cloud {
                            provider: entry.backend,
                            model: entry.model.clone(),
                        },
                    )
                });

                let max_tokens = provider_config.context_window;
                let messages = crate::local_model::context::assemble_context(
                    base_system_prompt,
                    user_prompt,
                    relevant_chunks,
                    max_tokens,
                    adaptive_mode,
                );

                eprintln!("Using {provider_name}...");
                if entry.backend == Provider::Local && provider_timeout >= 60 {
                    eprintln!(
                        "Waiting for local model (up to {provider_timeout}s; cold load may use most of this)…"
                    );
                }
                eprintln!("Contacting LLM...");

                // Local + CLI omitted → None override (cloud fallback 15);
                // explicit CLI / cloud providers → Some(budget).
                let complete_override = if entry.backend == Provider::Local {
                    complete_timeout_override(cli_timeout, AskTimeoutKind::Local, config)
                } else {
                    Some(provider_timeout)
                };

                match crate::local_model::client::complete_with_hard_deadline(
                    &provider_config,
                    &messages,
                    &crate::commands::ask::ask_completion_options(),
                    complete_override,
                ) {
                    Ok(response) => {
                        println!(
                            "\n{}",
                            "Response:".if_supports_color(Stream::Stdout, |s| s
                                .style(Style::new().bold().green()))
                        );
                        println!("{}", response.text);
                        println!(
                            "{}",
                            crate::commands::ask::gather::format_ask_meta_line(
                                evidence,
                                gather_ms,
                                crate::commands::ask::gather::ask_provider_token(response.provider),
                                crate::local_model::client::is_length_stop(
                                    response.stop_reason.as_deref()
                                ),
                            )
                        );
                        return crate::commands::ask::finish_printed_ask(
                            response.stop_reason.as_deref(),
                        );
                    }
                    Err(e) => {
                        if !crate::local_model::cloud_policy::CloudPolicy::from_env().is_forbidden()
                            && let Some(missing) =
                                crate::local_model::client::named_cloud_without_key(
                                    &provider_config,
                                )
                        {
                            return Err(miette::miette!("{missing}"));
                        }
                        let text = e.to_string();
                        let err_str = if entry.backend != Provider::Local
                            && text == crate::local_model::client::NO_MODEL_CONFIGURED
                        {
                            format!(
                                "{provider_name} is skipped: its API key or settings are missing"
                            )
                        } else {
                            crate::commands::ask::sanitize_error_for_logging(&text)
                        };
                        // M6: compact single-line for next-provider / degrade templates
                        // (multi-cause reports must not embed newlines).
                        let compact =
                            crate::local_model::client::compact_completion_error(&err_str);
                        if is_degradable_error(&e.to_string()) {
                            eprintln!(
                                "{}",
                                format!(
                                    "{provider_name} failed ({compact}); trying next provider..."
                                )
                                .if_supports_color(Stream::Stderr, |s| s.yellow())
                            );
                            tracing::warn!("{provider_name} failed: {compact}");
                            explain_cloud(&provider_config, config);
                            continue;
                        }
                        // Content-quality may still continue to next provider after red print.
                        eprintln!("{}", compact.if_supports_color(Stream::Stderr, |s| s.red()));
                        explain_cloud(&provider_config, config);
                        continue;
                    }
                }
            }
            Provider::Gemini => {
                eprintln!("Using {provider_name}...");
                match run_gemini_synthesis_with(
                    config,
                    base_system_prompt,
                    user_prompt,
                    relevant_chunks,
                    provider_timeout,
                    mode,
                    latest_packet,
                    adaptive_mode,
                    truncated,
                    entry.model.as_deref(),
                ) {
                    Ok(()) => {
                        println!(
                            "{}",
                            crate::commands::ask::gather::format_ask_meta_line(
                                evidence,
                                gather_ms,
                                crate::commands::ask::gather::ask_provider_token(entry.backend),
                                false,
                            )
                        );
                        return Ok(());
                    }
                    Err(e) => {
                        let err_str =
                            crate::commands::ask::sanitize_error_for_logging(&format!("{e}"));
                        if is_degradable_error(&err_str) {
                            eprintln!(
                                "{}",
                                format!(
                                    "{provider_name} failed ({err_str}); trying next provider..."
                                )
                                .if_supports_color(Stream::Stderr, |s| s.yellow())
                            );
                            tracing::warn!("{provider_name} failed: {err_str}");
                            continue;
                        }
                        eprintln!("{}", err_str.if_supports_color(Stream::Stderr, |s| s.red()));
                        continue;
                    }
                }
            }
        }
    }

    // All providers exhausted — degrade to context-only output (R4)
    eprintln!(
        "{}",
        "All providers exhausted. Degrading to context-only output."
            .if_supports_color(Stream::Stderr, |s| s.yellow())
    );
    let cause = if crate::local_model::client::chosen_cloud().is_some() {
        DegradeCause::CloudUnavailable
    } else {
        DegradeCause::LocalUnavailable
    };
    render_retrieved_context_for(relevant_chunks, cause);
    Ok(())
}

/// Apply an Ollama Cloud entry's `api_key_env` (0614 D1, spec §3.3.8).
fn apply_ollama_api_key_env(
    provider_config: &mut crate::config::model::LocalModelConfig,
    key_env: &str,
) {
    use crate::config::model::credentials::{
        CredentialResolver, OLLAMA_CLOUD_ENDPOINT_KEY_ENV, provider_key_names,
    };
    let name = key_env.trim();
    if provider_key_names(crate::config::model::Provider::OllamaCloud).contains(&name) {
        if let Some(key) = CredentialResolver::from_process().key(name) {
            provider_config.ollama_cloud_api_key = Some(key.value);
        }
        return;
    }
    if name == OLLAMA_CLOUD_ENDPOINT_KEY_ENV {
        // The Ollama Cloud arm pairs this key with OLLAMA_CLOUD_URL itself.
        return;
    }
    crate::config::model::credentials::warn_once(&format!(
        "warning: ignoring api_key_env = \"{name}\" in an [ask.providers] ollama_cloud entry; only OLLAMA_CLOUD_API_KEY, OLLAMA_API_KEY or {OLLAMA_CLOUD_ENDPOINT_KEY_ENV} may be named."
    ));
}

/// Run Gemini backend synthesis. Extracted from the `Backend::Gemini` arm so the
/// interactive cloud fallback in `degrade_to_context` can reuse it without
/// re-routing the whole command.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_gemini_synthesis(
    config: &Config,
    base_system_prompt: &str,
    user_prompt: &str,
    relevant_chunks: &[pruner::RankedChunk],
    timeout_secs: u64,
    mode: GeminiMode,
    latest_packet: &crate::impact::packet::ImpactPacket,
    adaptive_mode: crate::local_model::context::AdaptiveMode,
    truncated: bool,
) -> Result<()> {
    run_gemini_synthesis_with(
        config,
        base_system_prompt,
        user_prompt,
        relevant_chunks,
        timeout_secs,
        mode,
        latest_packet,
        adaptive_mode,
        truncated,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_gemini_synthesis_with(
    config: &Config,
    base_system_prompt: &str,
    user_prompt: &str,
    relevant_chunks: &[pruner::RankedChunk],
    timeout_secs: u64,
    mode: GeminiMode,
    latest_packet: &crate::impact::packet::ImpactPacket,
    adaptive_mode: crate::local_model::context::AdaptiveMode,
    truncated: bool,
    model_override: Option<&str>,
) -> Result<()> {
    // 0073: hard-block direct Gemini under CloudPolicy::Forbidden.
    if let Err(e) =
        crate::local_model::cloud_policy::deny_if_forbidden("run_gemini_synthesis blocked")
            .and_then(|()| {
                crate::local_model::cloud_policy::deny_if_not_pinned(
                    crate::config::model::Provider::Gemini,
                )
            })
    {
        return Err(miette::miette!("{e}"));
    }

    eprintln!("Using Gemini...");

    let budget_tokens = config.gemini.context_window;

    let user_prompt = if truncated {
        format!("{user_prompt}\n\n[Packet truncated for Gemini submission]")
    } else {
        user_prompt.to_string()
    };

    let messages = crate::local_model::context::assemble_context(
        base_system_prompt,
        &user_prompt,
        relevant_chunks,
        budget_tokens,
        adaptive_mode,
    );

    let final_sys_prompt = &messages[0].content;

    let mut final_usr_prompt = String::new();
    if messages.len() > 2 {
        final_usr_prompt.push_str("## Codebase Context Chunks\n\n");
        for msg in &messages[1..messages.len() - 1] {
            final_usr_prompt.push_str(&msg.content);
            final_usr_prompt.push_str("\n\n");
        }
    }
    if messages.len() > 1 {
        final_usr_prompt.push_str("User Question: ");
        if let Some(last) = messages.last() {
            final_usr_prompt.push_str(&last.content);
        }
    } else {
        final_usr_prompt.push_str(&user_prompt);
    }

    // Single sanitize pass (sanitize_for_egress); no second pass in run_query.
    let sanitize_result = crate::gemini::sanitize::sanitize_for_egress(&final_usr_prompt);
    let sanitized_user_prompt = sanitize_result.sanitized;

    let model = model_override
        .filter(|m| !m.is_empty())
        .map(|m| m.to_string())
        .unwrap_or_else(|| {
            crate::gemini::wrapper::select_gemini_model(&config.gemini, mode, latest_packet)
        });

    run_query(
        final_sys_prompt,
        &sanitized_user_prompt,
        Some(timeout_secs),
        &model,
        config.gemini.api_key.as_deref(),
    )
}

/// Graceful degradation: when the local completion model is
/// unreachable, warn the user, optionally offer an interactive switch to the
/// configured Gemini backend, and otherwise render the gathered retrieval
/// context directly. Returns `Ok(())` so `ask` never hard-fails on a
/// transport-level local-model outage.
///
/// Nothing goes to the cloud from here unless the person answers yes (0747).
/// The interactive Gemini prompt only fires when a Gemini key is configured
/// directly in `config.toml` (`config.gemini.api_key`), and is gated on
/// `util::term::is_interactive()` so it never blocks in non-interactive/CI
/// sessions.
pub(crate) fn degrade_to_context(
    config: &Config,
    relevant_chunks: &[pruner::RankedChunk],
    err: &str,
    gemini_synthesis: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let base_url = config
        .local_model
        .generation_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .unwrap_or(&config.local_model.base_url);
    eprintln!(
        "{}",
        degrade_warning(base_url, err).if_supports_color(Stream::Stderr, |s| s.yellow())
    );
    tracing::warn!("Local completion degraded to context render: {err}");
    explain_cloud(&config.local_model, config);

    if should_prompt_for_cloud(config, crate::util::term::is_interactive()) {
        use inquire::Confirm;
        let prompt = if is_timeout_error(err) {
            "Local model timed out. Try with Gemini instead? (Requires GEMINI_API_KEY)"
        } else {
            "Local model unavailable. Try with Gemini instead? (Requires GEMINI_API_KEY)"
        };
        if let Ok(true) = Confirm::new(prompt).with_default(false).prompt() {
            return gemini_synthesis();
        }
    }

    render_retrieved_context(relevant_chunks);
    Ok(())
}

/// Gate predicate for the interactive Gemini-switch prompt inside
/// `degrade_to_context`. Extracted as a pure helper so the gate condition is
/// unit-testable without driving the full degrade path (which would require
/// capturing stdout/stderr and an `inquire` prompt).
///
/// Under `CloudPolicy::Forbidden` always returns false (0073 — non-interactive
/// MCP and Forbidden never degrade→Gemini). Otherwise:
/// `interactive && config.gemini.api_key.is_some()`.
///
/// `interactive` is passed in (rather than read from `util::term` inside) so
/// tests can inject a deterministic value without mutating process env or
/// depending on whether stdin is a tty.
pub(crate) fn should_prompt_for_cloud(config: &Config, interactive: bool) -> bool {
    if crate::local_model::CloudPolicy::from_env().is_forbidden()
        || crate::local_model::cloud_policy::deny_if_not_pinned(
            crate::config::model::Provider::Gemini,
        )
        .is_err()
    {
        return false;
    }
    interactive && config.gemini.api_key.is_some()
}

/// Render gathered retrieval context to stdout when LLM synthesis is skipped.
/// Emits a deterministic, ranked view of the chunks that would have been sent
/// to the LLM (code snippets, KG neighborhood, documentation).
pub(crate) fn render_retrieved_context(chunks: &[pruner::RankedChunk]) {
    render_retrieved_context_for(chunks, DegradeCause::LocalUnavailable);
}

/// Why synthesis was skipped for a context-only render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DegradeCause {
    /// The local completion model was unavailable (existing degrade path).
    LocalUnavailable,
    /// `LEDGERFUL_NO_NETWORK` disabled model network access (0614 D2).
    NoNetwork,
    /// This machine's answers are off (`machine.toml`).
    MachineOff,
    /// The chosen cloud provider did not answer.
    CloudUnavailable,
}

/// Context-only render with the header for `cause`, on stdout (so MCP
/// callers, which only see stdout on success, receive the reason).
pub(crate) fn render_retrieved_context_for(chunks: &[pruner::RankedChunk], cause: DegradeCause) {
    println!(
        "\n{}",
        degrade_context_header_for(cause)
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().cyan()))
    );
    print!("{}", format_retrieved_context_body(chunks));
}

/// Spec-pinned header for the degraded-context render. Extracted as a pure
/// helper so the exact wording is unit-testable without capturing stdout.
pub(crate) fn degrade_context_header() -> &'static str {
    "Retrieved context (local model unavailable, skipping synthesis):"
}

/// Header for a context-only render by cause. `NoNetwork` names the offline
/// flag: `Retrieved context (synthesis skipped: Model network access is
/// disabled by LEDGERFUL_NO_NETWORK.):`
pub(crate) fn degrade_context_header_for(cause: DegradeCause) -> String {
    match cause {
        DegradeCause::LocalUnavailable => degrade_context_header().to_string(),
        DegradeCause::NoNetwork => format!(
            "Retrieved context (synthesis skipped: {}):",
            crate::local_model::MODEL_NETWORK_DISABLED_MSG
        ),
        DegradeCause::MachineOff => {
            "Retrieved context (synthesis skipped: answers are off on this machine):".to_string()
        }
        DegradeCause::CloudUnavailable => {
            "Retrieved context (synthesis skipped: the cloud provider did not answer):".to_string()
        }
    }
}

/// Spec-pinned warning emitted when the local completion model is unreachable
/// and `ask` degrades to graph/semantic search. Extracted as a pure helper so
/// the exact wording (including the configured URL) is unit-testable without
/// capturing stderr.
///
/// Prefer [`degrade_warning`] with an error string for error-aware wording (M5).
pub(crate) fn degrade_warning_unreachable(base_url: &str) -> String {
    format!(
        "Warning: Local completion model at {} is unreachable. Falling back to graph/semantic search.",
        crate::local_model::egress::shown_origin(base_url)
    )
}

/// Error-aware degrade warning (0158 M5): timeout/hard-deadline errors must
/// not claim the server "is unreachable".
pub(crate) fn degrade_warning(base_url: &str, err: &str) -> String {
    if is_timeout_error(err) {
        format!(
            "Warning: Local completion model at {} timed out waiting for a response. Falling back to graph/semantic search. Raise --timeout or local_model.timeout_secs, warm/preload the model, or try --backend gemini.",
            crate::local_model::egress::shown_origin(base_url)
        )
    } else {
        degrade_warning_unreachable(base_url)
    }
}

/// After a failed local model: how to allow the cloud, on stderr.
fn explain_cloud(local: &crate::config::model::LocalModelConfig, config: &Config) {
    let gemini_key = config.gemini.api_key.is_some();
    if let Some(hint) = crate::local_model::client::allow_cloud_hint(local, gemini_key) {
        eprintln!("{hint}");
    }
}

/// True when `err` indicates a hard deadline / read timeout (not TCP refused).
pub(crate) fn is_timeout_error(err: &str) -> bool {
    let lower = crate::local_model::client::failure_text(err).to_lowercase();
    // Prefer specific timeout markers over generic "unreachable".
    if lower.contains("unreachable") && !lower.contains("timed out") && !lower.contains("timeout") {
        return false;
    }
    lower.contains("timed out")
        || lower.contains("hard timeout")
        || lower.contains("first byte timeout")
        || (lower.contains("timeout") && !lower.contains("gateway timeout"))
}

/// Build the body of the degraded-context output as a string. Separated from
/// `render_retrieved_context` so the deterministic ranking/format is unit-testable
/// without capturing stdout.
pub(crate) fn format_retrieved_context_body(chunks: &[pruner::RankedChunk]) -> String {
    if chunks.is_empty() {
        return "(no retrieval context available for this query)\n".to_string();
    }
    // Deterministic order: highest score first, then by source for stable ties.
    let mut sorted: Vec<&pruner::RankedChunk> = chunks.iter().collect();
    sorted.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.source.cmp(&b.source))
    });
    let mut out = String::new();
    for (idx, chunk) in sorted.iter().enumerate() {
        out.push_str(&format!(
            "\n--- [{}] {} (score: {:.3}) ---\n",
            idx + 1,
            chunk.source,
            chunk.score
        ));
        out.push_str(&chunk.content);
        out.push('\n');
    }
    out
}

/// Classify a local-model error string as degradable (transport/unreachable/timeout
/// or transient server-unavailability) versus non-degradable (auth/rate-limit/other).
/// Degradable errors fall back to rendering retrieved context; non-degradable keep
/// the existing hard-fail behavior.
///
/// **0160 DoD-4:** multi-cause fallback reports often embed words like
/// `unreachable` / `timeout` even when the **primary** class is content-quality,
/// auth, or rate-limit. Those classes must remain **non-degradable** so legacy
/// terminal ask does not silent graph-success on empty/reasoning-only.
pub(crate) fn is_degradable_error(err: &str) -> bool {
    // cloud_policy_forbidden may embed "unreachable" in the message; treat it
    // as non-degradable for the interactive Gemini arm (context-only degrade
    // still happens when callers choose it, but we must not treat policy as a
    // soft transport failure that re-opens cloud paths).
    if err.contains(crate::local_model::CLOUD_POLICY_FORBIDDEN_CODE) {
        return false;
    }
    let lower = crate::local_model::client::failure_text(err).to_lowercase();

    // Content-quality (0159 tokens / 0160 primary) — never degradable, even when
    // the same multi-cause string also mentions unreachable/timeout.
    if lower.contains("reasoning only")
        || lower.contains("empty content")
        || lower.contains("empty message content")
        || lower.contains("primary: content-quality")
        || lower.contains("primary content-quality")
    {
        return false;
    }

    // Auth / rate-limit stay non-degradable (including multi-cause primary lines).
    if lower.contains("401")
        || lower.contains("403")
        || lower.contains("429")
        || lower.contains("rate limited")
        || lower.contains("primary: auth")
        || lower.contains("primary auth")
        || lower.contains("primary: rate-limit")
        || lower.contains("primary rate-limit")
    {
        return false;
    }

    // M4 / DoD-4b: cascade-aware hard-timeout (cloud was actually possible) must
    // hard-fail on the legacy terminal path so remediations are visible. Opaque
    // local-only "Hard timeout: … within Ns" without cascade context stays
    // degradable (transport soft-fail to retrieved context).
    if lower.contains("cloud cascade unfinished") {
        return false;
    }

    lower.contains("unreachable")
        || lower.contains("timed out")
        || lower.contains("connection refused")
        || lower.contains("timeout")
        || lower.contains("os error")
        || lower.contains("not reachable")
        || lower.contains("503")
        || lower.contains("502")
        || lower.contains("504")
        || lower.contains("service unavailable")
        || lower.contains("bad gateway")
        || lower.contains("gateway timeout")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;

    /// 0747: the explanation after a local failure does not change its class.
    #[test]
    fn cloud_explanation_does_not_change_classification() {
        let explained = "Local model server returned 500: boom\nNothing was sent to a cloud provider \
             for the local model server at http://127.0.0.1:50312, which failed.";
        assert!(!is_degradable_error(explained));
        assert!(!is_timeout_error(explained));
    }

    #[test]
    fn degradable_error_classification_transport() {
        assert!(is_degradable_error(
            "Local model server at http://127.0.0.1:1 is unreachable"
        ));
        assert!(is_degradable_error("Local model timed out after 5s"));
        assert!(is_degradable_error("connection refused (os error 10061)"));
        assert!(is_degradable_error("Local model not reachable at host"));
        assert!(is_degradable_error("Timed Out after 3s"));
    }

    #[test]
    fn degradable_error_classification_transient_server_unavailable() {
        assert!(is_degradable_error(
            "503 server error (Service Unavailable)"
        ));
        assert!(is_degradable_error("ollama returned 503: model warming"));
        assert!(is_degradable_error("502 server error (Bad Gateway)"));
        assert!(is_degradable_error("cloud returned 504: Gateway Timeout"));
        assert!(is_degradable_error("Service Unavailable"));
        assert!(is_degradable_error("Bad Gateway"));
        assert!(is_degradable_error("Gateway Timeout"));
        assert!(is_degradable_error("SERVICE UNAVAILABLE"));
        assert!(is_degradable_error("service unavailable"));
    }

    #[test]
    fn degradable_error_classification_non_degradable() {
        assert!(!is_degradable_error("401 server error (unauthorized)"));
        assert!(!is_degradable_error("rate limited. Wait a moment."));
        assert!(!is_degradable_error("Failed to parse completion response"));
        assert!(!is_degradable_error("returned empty message content"));
        assert!(!is_degradable_error("429 Too Many Requests"));
        assert!(!is_degradable_error("500 server error (internal)"));
        assert!(!is_degradable_error("cloud returned 500: boom"));
        assert!(!is_degradable_error(
            "cloud_policy_forbidden: local model at http://127.0.0.1:1 unreachable; cloud fallback denied"
        ));
    }

    /// 0160 DoD-4: multi-cause report with local unreachable + cloud reasoning-only
    /// must NOT degrade (would silent graph-success despite content-quality primary).
    #[test]
    fn degradable_error_multi_cause_content_quality_not_degradable() {
        let multi = "Cloud fallback exhausted after local attempt.\n\n\
Primary: content-quality — Ollama Cloud fallback returned empty content (reasoning only: 1996 chars)\n\
Local: Local model server at http://127.0.0.1:1 is unreachable\n\
Cloud: Ollama Cloud fallback returned empty content (reasoning only: 1996 chars)\n\n\
Next:\n\
- Start the local router / check base_url\n\
- Raise --timeout if cold\n";
        assert!(
            !is_degradable_error(multi),
            "content-quality multi-cause must be non-degradable despite unreachable/timeout words"
        );
        assert!(!is_degradable_error(
            "Cloud fallback exhausted: primary content-quality (reasoning only: 3 chars); local: unreachable; cloud: empty"
        ));
        assert!(!is_degradable_error(
            "Ollama Cloud fallback returned empty content (reasoning only: 10 chars)"
        ));
    }

    #[test]
    fn degradable_error_multi_cause_auth_and_rate_limit_not_degradable() {
        let auth = "Cloud fallback exhausted after local attempt.\n\n\
Primary: auth — Ollama Cloud returned 401: unauthorized\n\
Local: Local model server at http://127.0.0.1:1 is unreachable\n\
Cloud: Ollama Cloud returned 401: unauthorized\n";
        assert!(!is_degradable_error(auth));
        let rate = "Cloud fallback exhausted: primary rate-limit (OpenRouter rate limited); local: unreachable";
        assert!(!is_degradable_error(rate));
    }

    /// Codex R2 P2 / DoD-4b: cascade-aware hard-timeout must not be swallowed by
    /// degrade_to_context on the legacy ask path.
    #[test]
    fn degradable_error_cascade_aware_hard_timeout_not_degradable() {
        let cascade = "Hard timeout: request did not complete within 40s \
(local attempt + cloud cascade unfinished; primary budget 10s). \
Raise `--timeout` / `local_model.timeout_secs`, warm the model, or disable cloud fallback \
(clear ollama_cloud_* / OPENROUTER_API_KEY / GEMINI_API_KEY; or LEDGERFUL_CLOUD_POLICY=forbidden).";
        assert!(
            !is_degradable_error(cascade),
            "cascade-aware hard-timeout must hard-fail so operator sees remediations"
        );
        let cloud_only = "Hard timeout: request did not complete within 40s \
(cloud cascade unfinished (no local attempt configured); primary budget 10s). \
Raise `--timeout`.";
        assert!(!is_degradable_error(cloud_only));
        // Opaque local-only hard timeout (no cascade context) remains degradable.
        assert!(is_degradable_error(
            "Hard timeout: request did not complete within 30s"
        ));
    }

    #[test]
    fn format_retrieved_context_empty() {
        let body = format_retrieved_context_body(&[]);
        assert!(
            body.contains("no retrieval context available"),
            "expected empty marker, got: {body}"
        );
    }

    #[test]
    fn format_retrieved_context_sorted_and_ranked() {
        use crate::local_model::pruner::RankedChunk;
        let chunks = vec![
            RankedChunk {
                source: "src/b.rs:: low".to_string(),
                content: "low score body".to_string(),
                score: 0.2,
            },
            RankedChunk {
                source: "src/a.rs:: high".to_string(),
                content: "high score body".to_string(),
                score: 0.9,
            },
            RankedChunk {
                source: "src/c.rs:: mid".to_string(),
                content: "mid score body".to_string(),
                score: 0.5,
            },
        ];
        let body = format_retrieved_context_body(&chunks);
        let high_pos = body.find("high score body").unwrap();
        let mid_pos = body.find("mid score body").unwrap();
        let low_pos = body.find("low score body").unwrap();
        assert!(high_pos < mid_pos, "high must precede mid: {body}");
        assert!(mid_pos < low_pos, "mid must precede low: {body}");
        assert!(body.contains("src/a.rs:: high"));
        assert!(body.contains("score: 0.900"));
    }

    #[test]
    fn degrade_warning_pins_spec_text_for_unreachable() {
        let warning = degrade_warning("http://127.0.0.1:1", "connection refused");
        assert_eq!(
            warning,
            "Warning: Local completion model at http://127.0.0.1:1 is unreachable. Falling back to graph/semantic search."
        );
        assert_eq!(degrade_warning_unreachable("http://127.0.0.1:1"), warning);
        assert_eq!(
            degrade_context_header(),
            "Retrieved context (local model unavailable, skipping synthesis):"
        );
    }

    #[test]
    fn degrade_warning_error_aware_for_timeout() {
        let warning = degrade_warning(
            "http://127.0.0.1:8081",
            "Hard timeout: request did not complete within 300s",
        );
        assert!(
            warning.contains("timed out waiting for a response"),
            "timeout must not claim unreachable: {warning}"
        );
        assert!(
            !warning.contains("is unreachable"),
            "timeout must not claim unreachable: {warning}"
        );
        assert!(warning.contains("--timeout") || warning.contains("timeout_secs"));
    }

    #[test]
    fn is_timeout_error_classifies() {
        assert!(is_timeout_error("Local model server timed out after 15s"));
        assert!(is_timeout_error(
            "Hard timeout: request did not complete within 300s"
        ));
        assert!(is_timeout_error(
            "First byte timeout: model did not begin responding within 2s"
        ));
        assert!(!is_timeout_error(
            "Local model server at http://127.0.0.1:1 is unreachable"
        ));
        assert!(!is_timeout_error("connection refused (os error 10061)"));
        assert!(!is_timeout_error("cloud returned 504: Gateway Timeout"));
    }

    #[test]
    fn degrade_render_emits_spec_header_and_ranked_body() {
        use crate::local_model::pruner::RankedChunk;
        let chunks = vec![
            RankedChunk {
                source: "src/low.rs".to_string(),
                content: "low body".to_string(),
                score: 0.2,
            },
            RankedChunk {
                source: "src/high.rs".to_string(),
                content: "high body".to_string(),
                score: 0.9,
            },
        ];
        let header = degrade_context_header();
        let body = format_retrieved_context_body(&chunks);
        assert_eq!(
            header,
            "Retrieved context (local model unavailable, skipping synthesis):"
        );
        let high_pos = body.find("high body").unwrap();
        let low_pos = body.find("low body").unwrap();
        assert!(high_pos < low_pos, "high must precede low: {body}");
        assert!(body.contains("src/high.rs"));
        assert!(body.contains("score: 0.900"));
    }

    #[test]
    fn should_prompt_for_cloud_gate_skips_non_interactive_even_with_key() {
        let mut config = Config::default();
        config.gemini.api_key = Some("test-key".to_string());
        assert!(
            !should_prompt_for_cloud(&config, false),
            "non-interactive session must skip the cloud prompt even with a key configured"
        );
        assert!(should_prompt_for_cloud(&config, true));
    }

    #[test]
    fn should_prompt_for_cloud_gate_skips_when_no_key_configured() {
        let config = Config::default();
        assert!(!should_prompt_for_cloud(&config, true));
        assert!(!should_prompt_for_cloud(&config, false));
    }

    #[test]
    #[serial_test::serial(env)]
    fn should_prompt_for_cloud_gate_skips_under_forbidden() {
        mod env_guard {
            include!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/common/env_guard.rs"
            ));
        }
        use crate::local_model::cloud_policy::{CLOUD_POLICY_ENV, CLOUD_POLICY_FORBIDDEN_VALUE};
        use env_guard::TempEnv;

        let _pol = TempEnv::set(CLOUD_POLICY_ENV, CLOUD_POLICY_FORBIDDEN_VALUE);
        let mut config = Config::default();
        config.gemini.api_key = Some("test-key".to_string());
        assert!(
            !should_prompt_for_cloud(&config, true),
            "Forbidden must never prompt for Gemini degrade"
        );
    }
    /// 0614 DoD-6 (RED): the interactive degrade→Gemini prompt is suppressed
    /// under `LEDGERFUL_NO_NETWORK` even with a configured key and no policy marker.
    #[test]
    #[serial_test::serial(env)]
    fn degrade_prompt_suppressed_under_no_network() {
        mod env_guard {
            include!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/common/env_guard.rs"
            ));
        }
        use crate::local_model::cloud_policy::CLOUD_POLICY_ENV;
        use env_guard::TempEnv;

        let _pol = TempEnv::remove(CLOUD_POLICY_ENV);
        let _flag = TempEnv::set(crate::util::network::NO_NETWORK_ENV, "1");
        let mut config = Config::default();
        config.gemini.api_key = Some("test-key".to_string());
        assert!(
            !should_prompt_for_cloud(&config, true),
            "LEDGERFUL_NO_NETWORK must never prompt for Gemini degrade"
        );
    }
}

/// 0614 PR-3 (D1): `[ask.providers]` entries cannot redirect a credential or
/// leave an inherited destination in place.
#[cfg(test)]
mod origin_d1_tests {
    use super::*;
    use crate::config::model::{Provider, ProviderEntry};
    use crate::test_support::conn_probe::ConnProbe;
    use crate::test_support::provider_origins::TestProviderOrigins;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    const ISOLATED: &[&str] = &[
        "GEMINI_API_KEY",
        "OPENROUTER_API_KEY",
        "OPENROUTER_BASE_URL",
        "OPENROUTER_MODEL",
        "OLLAMA_CLOUD_API_KEY",
        "OLLAMA_API_KEY",
        "OLLAMA_CLOUD_URL",
        "OLLAMA_CLOUD_MODEL",
        "LEDGERFUL_CLOUD_POLICY",
        "LEDGERFUL_NO_NETWORK",
        "LEDGERFUL_MODEL_ALLOWED_ORIGINS",
        "LEDGERFUL_OPENROUTER_ENDPOINT_KEY",
        "LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY",
    ];

    fn isolate() -> Vec<TempEnv> {
        ISOLATED.iter().map(|k| TempEnv::remove(k)).collect()
    }

    fn run_entries(config: &Config, entries: &[ProviderEntry]) {
        let _ = execute_ask_with_providers(
            config,
            "system",
            "question",
            &[],
            Some(5),
            GeminiMode::Analyze,
            &crate::impact::packet::ImpactPacket::default(),
            crate::local_model::context::AdaptiveMode::CodebaseFocus,
            false,
            entries,
            &crate::commands::ask::gather::EvidenceCounts::default(),
            0,
        );
    }

    fn has_bearer(probe: &ConnProbe, key: &str) -> bool {
        let wanted = format!("Bearer {key}");
        probe.requests().iter().any(|head| {
            head.lines().any(|line| {
                line.split_once(':').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("authorization") && v.trim() == wanted
                })
            })
        })
    }

    /// DoD-21 (RED, M-03): a Local entry's `base_url` is the destination even
    /// when the resolved config carries a `generation_url`.
    #[test]
    #[serial_test::serial(env)]
    fn local_entry_base_url_overrides_inherited_generation_url() {
        let _iso = isolate();
        let sink = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new()
            .gemini(&format!("{}/v1beta/models", sink.url()))
            .openrouter(&format!("{}/api/v1", sink.url()));
        let inherited = ConnProbe::serve_model();
        let entry_target = ConnProbe::serve_model();
        let mut config = Config::default();
        config.local_model.base_url = inherited.url();
        config.local_model.generation_url = Some(inherited.url());
        config.local_model.generation_model = "test-model".to_string();
        let entries = [ProviderEntry {
            backend: Provider::Local,
            model: None,
            timeout_secs: Some(5),
            api_key_env: None,
            base_url: Some(entry_target.url()),
        }];
        run_entries(&config, &entries);
        assert_eq!(inherited.accepts(), 0, "inherited generation_url was used");
        assert!(entry_target.accepts() >= 1, "entry base_url not used");
    }

    /// R3 (RED): the legacy degradation warning names the origin only.
    #[test]
    fn degrade_warning_names_origin_only() {
        let url = "http://127.0.0.1:1/pathmarker?token=querymarker";
        for warning in [
            degrade_warning(url, "connection refused"),
            degrade_warning(url, "timed out after 5s"),
            degrade_warning_unreachable(url),
        ] {
            assert!(warning.contains("http://127.0.0.1:1"), "{warning}");
            assert!(
                !warning.contains("querymarker") && !warning.contains("pathmarker"),
                "{warning}"
            );
        }
    }

    /// 0747: a blank address in a project's list neither replaces the local
    /// model nor opens the way to a cloud provider.
    #[test]
    #[serial_test::serial(env)]
    fn blank_local_entry_address_stays_local() {
        let _iso = isolate();
        let cloud = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new().openrouter(&format!("{}/api/v1", cloud.url()));
        let _key = TempEnv::set("OPENROUTER_API_KEY", "sk-or-test-not-real");
        let local = ConnProbe::serve_model();
        let mut config = Config::default();
        config.local_model.base_url = local.url();
        config.local_model.generation_url = Some(String::new());
        config.local_model.generation_model = "test-model".to_string();
        config.local_model.timeout_secs = 5;
        config.ask.providers.priority = vec![ProviderEntry {
            backend: Provider::Local,
            model: None,
            timeout_secs: Some(5),
            api_key_env: None,
            base_url: Some(String::new()),
        }];
        let entries =
            crate::commands::ask::resolve_provider_entries(&config, None).expect("entries");
        run_entries(&config, &entries);
        assert_eq!(cloud.accepts(), 0, "the cloud was asked");
        assert!(local.accepts() >= 1, "the local model was not asked");
    }

    /// 0773: without a local server, each entry still asks only the service it
    /// names, whatever other cloud keys are set.
    #[test]
    #[serial_test::serial(env)]
    fn an_entry_asks_only_the_service_it_names() {
        let _iso = isolate();
        let gemini = ConnProbe::serve_model();
        let openrouter = ConnProbe::serve_model();
        let ollama = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new()
            .gemini(&format!("{}/v1beta/models", gemini.url()))
            .openrouter(&format!("{}/api/v1", openrouter.url()))
            .ollama_cloud_builtin(&ollama.url());
        let _gemini_key = TempEnv::set("GEMINI_API_KEY", "gemini-test-not-real");
        let _openrouter_key = TempEnv::set("OPENROUTER_API_KEY", "sk-or-test-not-real");
        let mut config = Config::default();
        config.local_model.ollama_cloud_url = Some(ollama.url());
        config.local_model.ollama_cloud_model = Some("model:cloud".to_string());
        config.local_model.ollama_cloud_api_key = Some("test-ollama-key-not-real".to_string());
        let entry = |backend| ProviderEntry {
            backend,
            model: None,
            timeout_secs: Some(5),
            api_key_env: None,
            base_url: None,
        };
        let accepts = || (gemini.accepts(), openrouter.accepts(), ollama.accepts());

        run_entries(&config, &[entry(Provider::Local)]);
        assert_eq!(accepts(), (0, 0, 0), "a local entry asked the cloud");

        let named = ProviderEntry {
            model: Some("some/listed-model".to_string()),
            ..entry(Provider::OpenRouter)
        };
        run_entries(&config, &[entry(Provider::Local), named]);
        assert_eq!((gemini.accepts(), ollama.accepts()), (0, 0));
        assert!(
            openrouter.accepts() >= 1,
            "the listed service was not asked"
        );

        assert!(
            openrouter
                .bodies()
                .iter()
                .any(|body| body.contains("some/listed-model")),
            "the model of the entry was not sent"
        );

        // An empty model means the default, not a model without a name.
        let sent = openrouter.bodies().len();
        let unnamed = ProviderEntry {
            model: Some(String::new()),
            ..entry(Provider::OpenRouter)
        };
        run_entries(&config, &[unnamed]);
        let bodies = openrouter.bodies();
        assert!(bodies.len() > sent, "the listed service was not asked");
        assert!(
            bodies[sent..]
                .iter()
                .all(|body| !body.replace(' ', "").contains("\"model\":\"\"")),
            "an empty model was sent"
        );

        let before = openrouter.accepts();
        run_entries(&config, &[entry(Provider::OllamaCloud)]);
        assert!(ollama.accepts() >= 1, "the listed service was not asked");
        assert_eq!((gemini.accepts(), openrouter.accepts()), (0, before));

        // Without its key an entry is skipped; the next one is asked.
        config.local_model.ollama_cloud_api_key = None;
        let ollama_before = ollama.accepts();
        run_entries(&config, &[entry(Provider::OllamaCloud)]);
        assert_eq!(accepts(), (0, before, ollama_before));
        run_entries(
            &config,
            &[entry(Provider::OllamaCloud), entry(Provider::OpenRouter)],
        );
        assert!(
            openrouter.accepts() > before,
            "the next entry was not asked"
        );
    }

    /// R2-P2 (RED): `ask --backend local` with a priority list that has no
    /// Local entry synthesizes one; the request goes to the effective
    /// generation URL, through ask's own entry resolution and rendering.
    #[test]
    #[serial_test::serial(env)]
    fn ask_backend_local_synthesized_entry_keeps_generation_url() {
        let _iso = isolate();
        let sink = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new()
            .gemini(&format!("{}/v1beta/models", sink.url()))
            .openrouter(&format!("{}/api/v1", sink.url()));
        let base = ConnProbe::serve_model();
        let generation = ConnProbe::serve_model();
        let mut config = Config::default();
        config.local_model.base_url = base.url();
        config.local_model.generation_url = Some(generation.url());
        config.local_model.generation_model = "test-model".to_string();
        config.local_model.timeout_secs = 5;
        config.ask.providers.priority = vec![ProviderEntry {
            backend: Provider::OllamaCloud,
            model: Some("model:cloud".to_string()),
            timeout_secs: Some(5),
            api_key_env: None,
            base_url: None,
        }];
        let entries = crate::commands::ask::resolve_provider_entries(
            &config,
            Some(crate::commands::ask::Backend::Local),
        )
        .expect("entries");
        assert_eq!(entries[0].backend, Provider::Local);
        run_entries(&config, &entries);
        assert!(
            generation.accepts() >= 1,
            "the configured generation endpoint was bypassed"
        );
        assert_eq!(
            base.accepts(),
            0,
            "the generic base_url was used for generation"
        );
    }

    /// R2 (replaces the bypassing `synthetic_entry_preserves_process_env_source`):
    /// a process-env generation URL on a remote origin stays host-named
    /// through `ask --backend local` entry synthesis and rendering.
    #[test]
    #[serial_test::serial(env)]
    fn synthetic_entry_preserves_process_env_source() {
        let _iso = isolate();
        let sink = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new()
            .gemini(&format!("{}/v1beta/models", sink.url()))
            .openrouter(&format!("{}/api/v1", sink.url()))
            .with_test_resolver("model.test");
        let remote = ConnProbe::serve_model();
        let url = format!("http://model.test:{}", remote.port());
        let _env_url = TempEnv::set("LEDGERFUL_LOCAL_GENERATION_URL", &url);
        let _base = TempEnv::remove("LEDGERFUL_LOCAL_MODEL_URL");
        let mut raw = crate::config::model::LocalModelConfig {
            generation_model: "test-model".to_string(),
            timeout_secs: 5,
            ..Default::default()
        };
        raw.base_url = String::new();
        let mut config = Config::default();
        config.local_model = crate::config::model::resolve_local_model_config(&raw);
        config.ask.providers.priority = vec![ProviderEntry {
            backend: Provider::OllamaCloud,
            model: Some("model:cloud".to_string()),
            timeout_secs: Some(5),
            api_key_env: None,
            base_url: None,
        }];
        let entries = crate::commands::ask::resolve_provider_entries(
            &config,
            Some(crate::commands::ask::Backend::Local),
        )
        .expect("entries");
        run_entries(&config, &entries);
        assert!(
            remote.accepts() >= 1,
            "process-env generation URL lost its source through ask"
        );
        assert_eq!(sink.accepts(), 0);
    }

    /// DoD-21 (RED): `api_key_env` on an Ollama Cloud entry may name only the
    /// Ollama key variables; any other variable is never sent.
    #[test]
    #[serial_test::serial(env)]
    fn api_key_env_limited_to_ollama_key_names() {
        let _iso = isolate();
        let sink = ConnProbe::serve_model();
        let ollama = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new()
            .gemini(&format!("{}/v1beta/models", sink.url()))
            .openrouter(&format!("{}/api/v1", sink.url()))
            .ollama_cloud_builtin(&ollama.url());
        let _secret = TempEnv::set("UNRELATED_SECRET_FOR_TEST", "unrelated-secret-not-real");
        let mut config = Config::default();
        config.local_model.base_url = String::new();
        let entries = [ProviderEntry {
            backend: Provider::OllamaCloud,
            model: Some("model:cloud".to_string()),
            timeout_secs: Some(5),
            api_key_env: Some("UNRELATED_SECRET_FOR_TEST".to_string()),
            base_url: Some(ollama.url()),
        }];
        run_entries(&config, &entries);
        assert!(
            !has_bearer(&ollama, "unrelated-secret-not-real"),
            "an arbitrary environment variable was sent as a bearer token"
        );
    }

    /// DoD-21 (RED): an Ollama Cloud entry `base_url` on a non-Ollama origin
    /// never receives the Ollama key.
    #[test]
    #[serial_test::serial(env)]
    fn entry_base_url_origin_checked() {
        let _iso = isolate();
        let sink = ConnProbe::serve_model();
        let other = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new()
            .gemini(&format!("{}/v1beta/models", sink.url()))
            .openrouter(&format!("{}/api/v1", sink.url()))
            .with_test_resolver("model.test");
        let _key = TempEnv::set("OLLAMA_CLOUD_API_KEY", "test-ollama-key-not-real");
        let mut config = Config::default();
        config.local_model.base_url = String::new();
        config.local_model.ollama_cloud_api_key = Some("test-ollama-key-not-real".to_string());
        let entries = [ProviderEntry {
            backend: Provider::OllamaCloud,
            model: Some("model:cloud".to_string()),
            timeout_secs: Some(5),
            api_key_env: None,
            base_url: Some(format!("http://model.test:{}", other.port())),
        }];
        run_entries(&config, &entries);
        assert_eq!(
            other.accepts(),
            0,
            "Ollama key sent to an entry-chosen origin"
        );
    }
}
