//! Legacy single-backend complete path for `ask` (no provider-priority chain).

use crate::commands::ask::gather::{
    EvidenceCounts, ask_backend_token, ask_provider_token, format_ask_meta_line,
};
use crate::commands::ask::render::{DegradeCause, render_retrieved_context_for};
use crate::commands::ask::{
    AskTimeoutKind, Backend, ask_completion_options, degrade_to_context, run_gemini_synthesis,
    sanitize_error_for_logging,
};
use crate::config::machine::AnswersMode;
use crate::config::model::{Config, Provider};
use crate::gemini::modes::GeminiMode;
use crate::impact::packet::ImpactPacket;
use crate::local_model::client::{CloudArm, resolve_cloud_arm};
use crate::local_model::context::AdaptiveMode;
use crate::local_model::pruner::RankedChunk;
use miette::Result;
use owo_colors::{OwoColorize, Stream, Style};

/// Named inputs for the legacy `match resolved_backend` complete path.
pub(crate) struct LegacyCompleteInputs<'a> {
    pub config: &'a Config,
    pub resolved_backend: Backend,
    pub timeout_kind: AskTimeoutKind,
    pub effective_timeout: u64,
    /// `--timeout` as given.
    pub cli_timeout: Option<u64>,
    pub complete_override: Option<u64>,
    pub gemini_timeout: u64,
    pub base_system_prompt: &'a str,
    pub user_prompt: &'a str,
    pub relevant_chunks: &'a [RankedChunk],
    pub latest_packet: &'a ImpactPacket,
    pub adaptive_mode: AdaptiveMode,
    pub truncated: bool,
    pub mode: GeminiMode,
    pub evidence: EvidenceCounts,
    pub gather_ms: u128,
}

/// The model that answered, on a machine with a default and a backup. Gemini
/// prints its own answer, so it has no `response`.
struct Answered {
    response: Option<crate::local_model::client::CompletionText>,
    provider: Provider,
    model: String,
}

/// `ask` on a machine with a backup: either part is asked the same way, and
/// the trailer names the one that answered.
fn execute_with_backup(inputs: LegacyCompleteInputs<'_>) -> Result<()> {
    let config = inputs.config;
    let attempt = || -> std::result::Result<Answered, String> {
        let provider = match crate::local_model::egress::machine_answers() {
            Some(AnswersMode::Cloud { provider, .. }) => provider,
            _ => Provider::Local,
        };
        if provider == Provider::Gemini {
            run_gemini_synthesis(
                config,
                inputs.base_system_prompt,
                inputs.user_prompt,
                inputs.relevant_chunks,
                inputs.gemini_timeout,
                inputs.mode,
                inputs.latest_packet,
                inputs.adaptive_mode,
                inputs.truncated,
            )
            .map_err(|e| e.to_string())?;
            return Ok(Answered {
                response: None,
                provider,
                model: crate::gemini::wrapper::select_gemini_model(
                    &config.gemini,
                    inputs.mode,
                    inputs.latest_packet,
                ),
            });
        }
        let model = if provider == Provider::Local {
            config.local_model.generation_model.clone()
        } else {
            match resolve_cloud_arm(provider, &config.local_model) {
                CloudArm::Ready(endpoint) => endpoint.model,
                _ => String::new(),
            }
        };
        let messages = crate::local_model::context::assemble_context(
            inputs.base_system_prompt,
            inputs.user_prompt,
            inputs.relevant_chunks,
            config.local_model.context_window,
            inputs.adaptive_mode,
        );
        eprintln!("Contacting LLM...");
        let response = crate::local_model::client::complete_attempt(
            &config.local_model,
            &messages,
            &ask_completion_options(),
            inputs.cli_timeout,
        )?;
        Ok(Answered {
            response: Some(response),
            provider,
            model,
        })
    };

    match crate::local_model::client::default_then_backup(attempt) {
        Ok(answered) => {
            let stop_reason = answered
                .response
                .as_ref()
                .and_then(|r| r.stop_reason.as_deref());
            if let Some(response) = &answered.response {
                println!(
                    "\n{}",
                    "Response:".if_supports_color(Stream::Stdout, |s| s
                        .style(Style::new().bold().green()))
                );
                println!("{}", response.text);
            }
            println!(
                "{} model={}",
                format_ask_meta_line(
                    &inputs.evidence,
                    inputs.gather_ms,
                    ask_provider_token(answered.provider),
                    crate::local_model::client::is_length_stop(stop_reason),
                ),
                answered.model
            );
            crate::commands::ask::finish_printed_ask(stop_reason)
        }
        Err(e) => {
            let error = sanitize_error_for_logging(&e);
            if e.starts_with(crate::local_model::client::BOTH_FAILED)
                || crate::commands::ask::render::is_degradable_error(&e)
            {
                eprintln!("{}", error.if_supports_color(Stream::Stderr, |s| s.red()));
                crate::commands::ask::render::render_retrieved_context(inputs.relevant_chunks);
                return Ok(());
            }
            let compact = crate::local_model::client::compact_completion_error(&error);
            Err(miette::miette!("Model failed: {compact}"))
        }
    }
}

pub(crate) fn execute_legacy_complete(inputs: LegacyCompleteInputs<'_>) -> Result<()> {
    if crate::local_model::egress::machine_backup().is_some() {
        return execute_with_backup(inputs);
    }
    let LegacyCompleteInputs {
        config,
        resolved_backend,
        timeout_kind,
        effective_timeout,
        cli_timeout: _,
        complete_override,
        gemini_timeout,
        base_system_prompt,
        user_prompt,
        relevant_chunks,
        latest_packet,
        adaptive_mode,
        truncated,
        mode,
        evidence,
        gather_ms,
    } = inputs;

    match resolved_backend {
        Backend::Local | Backend::OllamaCloud | Backend::OpenRouter => {
            // Cloud egress is sanitized once inside `complete_with_options` (RT-A1,
            // 0534) before any Ollama Cloud / OpenRouter / Gemini-fallback call. The
            // Local arm stays raw by design (local-first). Do not sanitize again here.
            let max_tokens = config.local_model.context_window;

            // B2: skip fixed 5s Local HTTP probe — status classification
            // (401/429/503) happens on the complete path (L1). Reachability
            // and connect budgets live in complete (B2b/B3).

            let messages = crate::local_model::context::assemble_context(
                base_system_prompt,
                user_prompt,
                relevant_chunks,
                max_tokens,
                adaptive_mode,
            );

            // Show progress indicator before LLM call with backend selection
            eprintln!("Using local/cloud model...");
            // With a chosen cloud provider the local model is not asked (0747).
            let chosen = crate::local_model::client::chosen_cloud();
            // B4: wait honesty when Local effective budget is large enough
            // that cold load may consume most of it.
            if chosen.is_none()
                && matches!(timeout_kind, AskTimeoutKind::Local)
                && effective_timeout >= 60
            {
                eprintln!(
                    "Waiting for local model (up to {effective_timeout}s; cold load may use most of this)…"
                );
            }
            eprintln!("Contacting LLM...");

            match crate::local_model::client::complete_with_hard_deadline(
                &config.local_model,
                &messages,
                &ask_completion_options(),
                complete_override,
            ) {
                Ok(response) => {
                    let heading = if chosen.is_some() {
                        "Response:"
                    } else {
                        "Local Model Response:"
                    };
                    println!(
                        "\n{}",
                        heading.if_supports_color(Stream::Stdout, |s| s
                            .style(Style::new().bold().green()))
                    );
                    println!("{}", response.text);
                    println!(
                        "{}",
                        format_ask_meta_line(
                            &evidence,
                            gather_ms,
                            chosen.map_or(ask_backend_token(resolved_backend), ask_provider_token),
                            crate::local_model::client::is_length_stop(
                                response.stop_reason.as_deref()
                            ),
                        )
                    );
                    crate::commands::ask::finish_printed_ask(response.stop_reason.as_deref())
                }
                Err(e) => {
                    let raw = e.to_string();
                    let err_str = sanitize_error_for_logging(&raw);
                    // M6/M7: compact for degrade path and miette; full multi-line once on stderr.
                    let compact = crate::local_model::client::compact_completion_error(&err_str);
                    if let Some(provider) = chosen {
                        let failed = format!("{} failed: {compact}", provider.display_name());
                        if !crate::commands::ask::render::is_degradable_error(&raw) {
                            return Err(miette::miette!("{failed}"));
                        }
                        eprintln!(
                            "{}",
                            failed.if_supports_color(Stream::Stderr, |s| s.yellow())
                        );
                        render_retrieved_context_for(
                            relevant_chunks,
                            DegradeCause::CloudUnavailable,
                        );
                        return Ok(());
                    }
                    if crate::commands::ask::render::is_degradable_error(&raw) {
                        // Transport-level failure during synthesis — degrade
                        // to context render instead of hard-failing.
                        return degrade_to_context(config, relevant_chunks, &compact, || {
                            run_gemini_synthesis(
                                config,
                                base_system_prompt,
                                user_prompt,
                                relevant_chunks,
                                gemini_timeout,
                                mode,
                                latest_packet,
                                adaptive_mode,
                                truncated,
                            )?;
                            println!(
                                "{}",
                                format_ask_meta_line(
                                    &evidence,
                                    gather_ms,
                                    ask_backend_token(Backend::Gemini),
                                    false,
                                )
                            );
                            Ok(())
                        });
                    }
                    // Full multi-cause report once on terminal (M6/M7).
                    eprintln!("{}", err_str.if_supports_color(Stream::Stderr, |s| s.red()));
                    // Timeout remediations when **local** cause is timeout even if
                    // primary is cloud content-quality (0160). For multi-cause reports,
                    // only inspect the Local: section (Next: may mention --timeout generically).
                    let local_timeout =
                        if crate::local_model::client::is_multi_cause_fallback_error(&raw) {
                            crate::local_model::client::local_cause_is_timeout(&raw)
                        } else {
                            crate::commands::ask::render::is_timeout_error(&raw)
                        };
                    if local_timeout {
                        eprintln!(
                            "{}",
                            format!(
                                "Hint: Local model timed out after ~{effective_timeout}s. Raise --timeout or local_model.timeout_secs; warm/preload the model; or try --backend gemini."
                            )
                            .if_supports_color(Stream::Stderr, |s| s.yellow())
                        );
                    }
                    if raw.contains("401") {
                        eprintln!(
                            "{}",
                            "Hint: Check your OLLAMA_CLOUD_API_KEY or ollama_key in config.toml"
                                .if_supports_color(Stream::Stderr, |s| s.yellow())
                        );
                    }
                    if raw.contains("api.ollama.com") {
                        eprintln!(
                            "{}",
                            "Hint: Use ollama_cloud_url = \"https://ollama.com/api\" (native) or \"https://ollama.com\" (OpenAI-compatible)"
                                .if_supports_color(Stream::Stderr, |s| s.yellow())
                        );
                    }
                    // M7: miette compact single-line — never dump full multi-line body twice.
                    Err(miette::miette!("Local model failed: {compact}"))
                }
            }
        }
        Backend::Gemini => {
            run_gemini_synthesis(
                config,
                base_system_prompt,
                user_prompt,
                relevant_chunks,
                gemini_timeout,
                mode,
                latest_packet,
                adaptive_mode,
                truncated,
            )?;
            println!(
                "{}",
                format_ask_meta_line(
                    &evidence,
                    gather_ms,
                    ask_backend_token(resolved_backend),
                    false,
                )
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_model::egress;
    use crate::test_support::provider_origins::TestProviderOrigins;
    use httpmock::prelude::*;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    /// 0751: `ask` reaches Gemini by its own path; both orders ask each model
    /// once.
    #[test]
    #[serial_test::serial(env)]
    fn gemini_as_default_or_backup_asks_each_model_once() {
        let _policy = TempEnv::remove(crate::local_model::cloud_policy::CLOUD_POLICY_ENV);
        let _network = TempEnv::remove(crate::util::network::NO_NETWORK_ENV);
        let _key = TempEnv::set("GEMINI_API_KEY", "test-gemini-key-not-real");
        let dir = tempfile::tempdir().expect("hermetic cwd");
        let _cwd = crate::tests::DirGuard::new(dir.path());
        for (mode, local_status, gemini_status) in [
            (
                AnswersMode::LocalThenCloud {
                    provider: Provider::Gemini,
                    model: None,
                },
                500,
                200,
            ),
            (
                AnswersMode::CloudThenLocal {
                    provider: Provider::Gemini,
                    model: None,
                },
                200,
                401,
            ),
        ] {
            let local = MockServer::start();
            let local_requests = local.mock(|when, then| {
                when.method(httpmock::Method::POST)
                    .path("/v1/chat/completions");
                then.status(local_status)
                    .header("Content-Type", "application/json")
                    .json_body(serde_json::json!({
                        "choices": [{ "message": { "content": "from here" } }]
                    }));
            });
            let gemini = MockServer::start();
            let gemini_requests = gemini.mock(|when, then| {
                when.method(httpmock::Method::POST)
                    .path_includes(":generateContent");
                then.status(gemini_status)
                    .header("Content-Type", "application/json")
                    .json_body(serde_json::json!({
                        "candidates": [{ "content": { "parts": [{ "text": "from Gemini" }] } }]
                    }));
            });
            let _origins =
                TestProviderOrigins::new().gemini(&format!("{}/v1beta/models", gemini.base_url()));
            egress::publish_host_config(
                egress::begin_host_config_load(),
                std::iter::empty(),
                Some(mode),
            );
            let mut config = Config::default();
            config.local_model.base_url = local.base_url();
            config.local_model.generation_model = "test-model".to_string();
            let packet = ImpactPacket::default();
            let result = execute_legacy_complete(LegacyCompleteInputs {
                config: &config,
                resolved_backend: Backend::Local,
                timeout_kind: AskTimeoutKind::Local,
                effective_timeout: 5,
                cli_timeout: Some(5),
                complete_override: Some(5),
                gemini_timeout: 5,
                base_system_prompt: "system",
                user_prompt: "question",
                relevant_chunks: &[],
                latest_packet: &packet,
                adaptive_mode: AdaptiveMode::ChangesFocus,
                truncated: false,
                mode: GeminiMode::default(),
                evidence: EvidenceCounts::default(),
                gather_ms: 0,
            });
            egress::clear_host_config_origins();
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(local_requests.calls(), 1);
            assert_eq!(gemini_requests.calls(), 1);
        }
    }
}
