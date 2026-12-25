use crate::commands::ask::gather::{
    format_gather_elapsed_ms, gather_impact_and_bridge, gather_semantic_and_kg,
    global_system_prompt,
};
use crate::commands::ask::legacy_complete::{LegacyCompleteInputs, execute_legacy_complete};
use crate::commands::ask::{
    Backend, build_ask_user_prompt, resolve_backend, resolve_provider_entries,
};
use crate::commands::helpers::{get_layout, load_ledger_config};
use crate::config::machine::AnswersMode;
use crate::config::model::{Config, Provider};
use crate::gemini::modes::GeminiMode;
use crate::index::warn_if_stale;
use crate::observability::stage::stage_span;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use miette::Result;
use owo_colors::{OwoColorize, Stream};

use std::time::Instant;

const MIN_CONTEXT_CHARS: usize = 32_768;

/// Named inputs for [`execute_ask`] (not clap `AskArgs`).
#[derive(Debug, Clone)]
pub struct ExecuteAskOpts {
    pub query: Option<String>,
    pub semantic: bool,
    pub limit: usize,
    pub mode: GeminiMode,
    pub narrative: bool,
    pub backend: Option<Backend>,
    pub auto_index: bool,
    pub timeout_secs: Option<u64>,
    pub no_kg_fallback: bool,
    pub auto_scan: bool,
}

/// `ask` under `LEDGERFUL_NO_NETWORK` (0614 D2, spec §3.1.4).
///
/// An explicit cloud backend, or nothing retrieved, is a required model call:
/// fail with the `cloud_policy_forbidden` code and the D2 sentence. Otherwise
/// render the retrieved context under a stdout header that names the flag and
/// exit 0. Provider settings are not consulted and nothing is contacted.
fn offline_ask_decision(
    explicit_backend: Option<Backend>,
    relevant_chunks: &[crate::local_model::pruner::RankedChunk],
    refusal: crate::local_model::egress::EgressRefusal,
) -> Result<()> {
    let explicit_cloud = matches!(
        explicit_backend,
        Some(Backend::Gemini | Backend::OllamaCloud | Backend::OpenRouter)
    );
    if explicit_cloud || relevant_chunks.is_empty() {
        return Err(miette::miette!("{refusal}"));
    }
    crate::commands::ask::render::render_retrieved_context_for(
        relevant_chunks,
        crate::commands::ask::render::DegradeCause::NoNetwork,
    );
    Ok(())
}

/// A cloud `--backend` on the command line, when it can be used, stands above
/// this machine's answers choice for this one command.
fn explicit_cloud_backend(
    backend: Option<Backend>,
    config: &Config,
) -> Option<crate::local_model::egress::ExplicitCloud> {
    let provider = match backend? {
        Backend::Local => return None,
        Backend::Gemini => {
            crate::config::model::credentials::gemini_api_key(config.gemini.api_key.as_deref())?;
            Provider::Gemini
        }
        Backend::OllamaCloud => Provider::OllamaCloud,
        Backend::OpenRouter => Provider::OpenRouter,
    };
    Some(crate::local_model::egress::allow_explicit_cloud(provider))
}

/// With a backup on this machine, `--backend` still means one model: the
/// named local model may be either part, and nothing else is asked. A usable
/// cloud name is handled by [`explicit_cloud_backend`].
fn one_backend_only(
    backend: Option<Backend>,
) -> Option<crate::local_model::egress::AnswersOverride> {
    use crate::local_model::egress;
    let backend = backend?;
    let backup = egress::machine_backup()?;
    let default = egress::machine_answers()?;
    let only = if backend == Backend::Local && backup == AnswersMode::Local {
        backup
    } else {
        default
    };
    Some(egress::override_answers(only))
}

/// `ask` on a machine with answers off: the retrieved context, no model call.
fn machine_off_decision(relevant_chunks: &[crate::local_model::pruner::RankedChunk]) -> Result<()> {
    if relevant_chunks.is_empty() {
        return Err(miette::miette!(
            "Answers are off on this machine and nothing was retrieved. See `ledgerful config models`."
        ));
    }
    crate::commands::ask::render::render_retrieved_context_for(
        relevant_chunks,
        crate::commands::ask::render::DegradeCause::MachineOff,
    );
    Ok(())
}

/// Entry point for the `ledgerful ask` CLI subcommand.
///
/// `timeout_secs` is the optional CLI `--timeout` override (U22 / 0158).
/// When `None`, backends resolve their own defaults (Local →
/// `local_model.timeout_secs` 300-class, Gemini → 120-class, other cloud 15).
/// Explicit `Some(n)` always wins for all backends.
pub fn execute_ask(opts: ExecuteAskOpts) -> Result<()> {
    let ExecuteAskOpts {
        query,
        semantic,
        limit,
        mode,
        narrative,
        backend,
        auto_index,
        timeout_secs,
        no_kg_fallback,
        auto_scan,
    } = opts;

    let layout = get_layout()?;
    let config = load_ledger_config(&layout)?;
    let _explicit_cloud = explicit_cloud_backend(backend, &config);
    let _one_backend = one_backend_only(backend);

    layout.ensure_state_dir()?;
    let storage = StorageManager::init_with_layout(&layout)?;
    let storage = prepare_ask_storage(storage, &layout, &config, auto_index)?;

    if try_early_ask_routes(&query, &storage, &layout)? {
        return Ok(());
    }

    let explicit_semantic = semantic;
    let mut gathered;
    let gather_ms;
    {
        let _stage = stage_span!("ask_gather").entered();
        let started = Instant::now();
        gathered = gather_impact_and_bridge(&storage, &layout, &config, &query, auto_scan)?;
        gather_semantic_and_kg(
            &mut gathered,
            &storage,
            &layout,
            &config,
            explicit_semantic,
            auto_index,
            limit,
            no_kg_fallback,
        );
        gather_ms = started.elapsed().as_millis();
        eprintln!(
            "{}",
            format_gather_elapsed_ms(gather_ms).if_supports_color(Stream::Stderr, |s| s.dimmed())
        );
    }
    let semantic = (explicit_semantic || gathered.is_global) && !gathered.gather_skipped_trivial;

    if gathered.relevant_chunks.is_empty()
        && (gathered.is_global || semantic)
        && !gathered.gather_skipped_trivial
    {
        println!("Note: no retrieved snippets for this query.");
        if gathered.evidence.read_failed > 0 {
            eprintln!(
                "Note: {} source file(s) could not be read.",
                gathered.evidence.read_failed
            );
        }
        return Ok(());
    }

    // 0614 D2 (P7): decided once, after retrieval and before any backend
    // resolution, validation or provider chain.
    if let Err(refusal) = crate::local_model::egress::check_offline() {
        return offline_ask_decision(backend, &gathered.relevant_chunks, refusal);
    }
    if crate::local_model::egress::machine_answers() == Some(AnswersMode::Off) {
        return machine_off_decision(&gathered.relevant_chunks);
    }

    let resolved_backend = resolve_backend(&config, backend);
    validate_backend_configured(&config, backend, resolved_backend)?;

    let adaptive_mode = if semantic {
        crate::local_model::context::AdaptiveMode::CodebaseFocus
    } else {
        crate::local_model::context::AdaptiveMode::ChangesFocus
    };

    // Token budget consistency
    let budget_tokens = context_window(&config, backend, resolved_backend);
    let char_limit = (budget_tokens as u64 * 4 * 80 / 100).max(MIN_CONTEXT_CHARS as u64) as usize;
    // `truncate_for_context` never clears `packet.changes`, so computing the
    // diff first sees the same `take(8)` change set as before the reorder.
    let review_diff = review_diff_for_ask(
        mode,
        gathered.is_global,
        gathered.live_tree_clean,
        &gathered.latest_packet,
        &layout,
        char_limit,
    );
    let packet_target =
        crate::commands::ask::context::packet_target_after_diff(char_limit, review_diff.as_deref());
    let truncated = gathered.latest_packet.truncate_for_context(packet_target);

    let user_prompt = build_ask_user_prompt(
        &gathered.query_string,
        gathered.is_global,
        narrative,
        &gathered.latest_packet,
        gathered.live_tree_clean,
        mode,
        review_diff.as_deref(),
    );

    let base_system_prompt = if gathered.is_global {
        global_system_prompt(
            gathered.gather_skipped_trivial,
            gathered.include_kg_neighborhood,
        )
        .to_string()
    } else {
        crate::gemini::modes::build_system_prompt(mode)
    };

    // 0158: backend-aware timeout. Prefer explicit CLI --backend for kind
    // (M6: collapsed OllamaCloud→Local must not get 300s local load budget).
    let timeout_kind =
        crate::commands::ask::AskTimeoutKind::from_backends(backend, resolved_backend);
    let effective_timeout =
        crate::commands::ask::resolve_ask_timeout(timeout_secs, timeout_kind, &config);
    let complete_override =
        crate::commands::ask::complete_timeout_override(timeout_secs, timeout_kind, &config);
    // Gemini primary always resolves via Gemini kind (120-class when omitted).
    let gemini_timeout = crate::commands::ask::resolve_ask_timeout(
        timeout_secs,
        crate::commands::ask::AskTimeoutKind::Gemini,
        &config,
    );

    {
        let _stage = stage_span!("ask_complete").entered();
        // TA14: If a provider priority list is configured, try each provider
        // in order, falling back to the next on degradable errors. If all
        // providers fail, degrade to context-only output (R4).
        let trailer_counts = gathered.evidence;
        if !config.ask.providers.priority.is_empty() {
            let entries =
                resolve_provider_entries(&config, backend).map_err(|e| miette::miette!("{e}"))?;
            return crate::commands::ask::execute_ask_with_providers(
                &config,
                &base_system_prompt,
                &user_prompt,
                &gathered.relevant_chunks,
                timeout_secs,
                mode,
                &gathered.latest_packet,
                adaptive_mode,
                truncated,
                &entries,
                &trailer_counts,
                gather_ms,
            );
        }

        execute_legacy_complete(LegacyCompleteInputs {
            config: &config,
            resolved_backend,
            timeout_kind,
            effective_timeout,
            cli_timeout: timeout_secs,
            complete_override,
            gemini_timeout,
            base_system_prompt: &base_system_prompt,
            user_prompt: &user_prompt,
            relevant_chunks: &gathered.relevant_chunks,
            latest_packet: &gathered.latest_packet,
            adaptive_mode,
            truncated,
            mode,
            evidence: trailer_counts,
            gather_ms,
        })
    }
}

/// Assemble ReviewPatch diffs only for a non-global dirty tree. Other modes
/// skip git. `open_repo` failure yields empty summaries and still runs the
/// dirty payload helper — Ask must not hard-fail or claim the tree is clean.
fn review_diff_for_ask(
    mode: GeminiMode,
    is_global: bool,
    live_tree_clean: bool,
    packet: &crate::impact::packet::ImpactPacket,
    layout: &Layout,
    char_limit: usize,
) -> Option<String> {
    if mode != GeminiMode::ReviewPatch || is_global || live_tree_clean {
        return None;
    }
    let mut path_owned: Vec<String> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    match crate::git::repo::open_repo(layout.root.as_std_path()) {
        Ok(repo) => {
            for change in packet.changes.iter().take(8) {
                path_owned.push(change.path.to_string_lossy().into_owned());
                if let Some(summary) = crate::git::diff::get_diff_summary(&repo, &change.path) {
                    parts.push(summary);
                }
            }
        }
        Err(_) => {
            for change in packet.changes.iter().take(8) {
                path_owned.push(change.path.to_string_lossy().into_owned());
            }
        }
    }
    let path_refs: Vec<&str> = path_owned.iter().map(String::as_str).collect();
    crate::commands::ask::context::assemble_review_diff(
        &parts,
        &path_refs,
        live_tree_clean,
        char_limit,
    )
}

fn prepare_ask_storage(
    storage: StorageManager,
    layout: &Layout,
    config: &Config,
    auto_index: bool,
) -> Result<StorageManager> {
    let threshold = config.index.stale_threshold_days;
    let non_interactive = crate::index::staleness::is_non_interactive();
    if auto_index {
        let (storage, _) = crate::index::staleness::try_auto_index(storage, threshold, layout)?;
        return Ok(storage);
    }
    if non_interactive {
        // Non-interactive mode: skip auto-index prompt, just warn
        warn_if_stale(&storage, threshold);
        return Ok(storage);
    }
    let is_stale = warn_if_stale(&storage, threshold);
    if is_stale && crate::util::term::is_interactive() {
        use inquire::Confirm;
        if let Ok(true) = Confirm::new("Index is stale. Would you like to run auto-index now?")
            .with_default(true)
            .prompt()
        {
            eprintln!("Running auto-indexing...");
            let (storage, _) = crate::index::staleness::try_auto_index(storage, threshold, layout)?;
            return Ok(storage);
        }
    }
    Ok(storage)
}

/// CG-F20 → ProductDocs (0139) → CG-F31. Returns `true` when the query was
/// answered without an LLM backend.
fn try_early_ask_routes(
    query: &Option<String>,
    storage: &StorageManager,
    layout: &Layout,
) -> Result<bool> {
    // Graph-first routing (CG-F20): exact structural questions (callers,
    // callees, route ownership, symbol definitions) are answered directly
    // from the index/graph, with file+line citations, instead of being
    // handed to the LLM as just another context chunk. This runs before any
    // LLM-backend validation or bridge/context work so these queries never
    // require a configured LLM backend. The LLM is only consulted as a
    // fallback when the intent isn't recognized or the structured resolver
    // finds nothing.
    if let Some(q) = query
        && let Some(intent) = crate::commands::ask_routing::parse_intent(q)
    {
        match crate::commands::ask_routing::resolve_intent(&intent, storage.get_connection()) {
            Ok(Some(resolved)) => {
                println!(
                    "{}",
                    "Exact structural query resolved via index routing."
                        .if_supports_color(Stream::Stdout, |s| s.cyan())
                );
                println!("\n{resolved}");
                return Ok(true);
            }
            Ok(None) => {
                // 0142: SymbolDefinition → secondary FTS + honest local miss
                // (no LLM invent of "no codebase" while search can answer).
                // CallersOf / CalleesOf / ListRoutes / RouteOwner keep fall-through.
                if matches!(
                    intent,
                    crate::commands::ask_routing::ExactIntent::ListRoutes
                        | crate::commands::ask_routing::ExactIntent::RouteOwner(_)
                ) && let Some(note) = crate::index::derived_rows::note(
                    storage.get_connection(),
                    &[crate::index::derived_rows::DerivedTable::ApiRoutes],
                ) {
                    eprintln!("{note}");
                }
                let explanation = match intent {
                    crate::commands::ask_routing::ExactIntent::SymbolDefinition(ref t) => {
                        let hits = crate::commands::ask_routing::search_symbol_secondary(layout, t);
                        if !hits.is_empty() {
                            println!(
                                "{}",
                                crate::commands::ask_routing::LOCAL_GROUNDING_SEARCH_BANNER
                                    .if_supports_color(Stream::Stdout, |s| s.cyan())
                            );
                            println!(
                                "\n{}",
                                crate::commands::ask_routing::format_search_evidence(t, &hits)
                            );
                            return Ok(true);
                        }
                        println!(
                            "{}",
                            crate::commands::ask_routing::LOCAL_GROUNDING_MISS_BANNER
                                .if_supports_color(Stream::Stdout, |s| s.cyan())
                        );
                        println!(
                            "\n{}",
                            crate::commands::ask_routing::format_local_grounding_miss(t)
                        );
                        return Ok(true);
                    }
                    crate::commands::ask_routing::ExactIntent::CallersOf(ref t) => {
                        format!("searched for callers of `{}`", t)
                    }
                    crate::commands::ask_routing::ExactIntent::CalleesOf(ref t) => {
                        format!("searched for callees of `{}`", t)
                    }
                    crate::commands::ask_routing::ExactIntent::ListRoutes => {
                        "searched for API routes".to_string()
                    }
                    crate::commands::ask_routing::ExactIntent::RouteOwner(ref t) => {
                        format!("searched for handlers of route `{}`", t)
                    }
                };
                eprintln!(
                    "{}",
                    format!(
                        "No structural results found ({}). Falling back to semantic search...",
                        explanation
                    )
                    .if_supports_color(Stream::Stderr, |s| s.yellow())
                );
                // No indexed results for this structural query; fall through to semantic/LLM
            }
            Err(e) => {
                tracing::warn!("Exact intent routing failed: {e}; falling through to semantic");
            }
        }
    }

    // Product-docs / Daily 5 routing (0139): product-usage questions about
    // the agent default path are answered from skill Daily 5 + live clap
    // about text before any LLM backend. Wire order is load-bearing:
    // CG-F20 → ProductDocs → CG-F31 → LLM, so "session start commands"
    // is not swallowed by GenericDiscovery (operator-surface-policy.md §2).
    if let Some(q) = query
        && crate::commands::ask_routing::parse_product_docs_intent(q).is_some()
    {
        let corpus = crate::commands::ask_routing::build_command_corpus();
        let answer = crate::commands::ask_routing::build_daily5_answer(&corpus);
        println!(
            "{}",
            crate::commands::ask_routing::PRODUCT_DOCS_DAILY5_BANNER
                .if_supports_color(Stream::Stdout, |s| s.cyan())
        );
        println!("\n{answer}");
        return Ok(true);
    }

    // Command-discovery / repo-health routing (CG-F31): operator-intent
    // questions about *which CLI command* to run (e.g. "what commands show
    // repo health?") are answered directly from the live clap command
    // corpus, with the same early-exit shape as the CG-F20 block above. This
    // also runs before any LLM-backend validation, so on a successful
    // resolution the backend-selection chatter below (`Contacting LLM...`,
    // `Using Gemini...`) is never reached for this query class. Conservative
    // by construction: `parse_command_discovery_intent` returns `None` for
    // anything that isn't clearly a command-discovery question (including
    // CG-F20 structural questions and narrative/implementation questions),
    // so this falls through to existing behavior unchanged in that case.
    if let Some(q) = query
        && let Some(discovery_intent) =
            crate::commands::ask_routing::parse_command_discovery_intent(q)
    {
        let corpus = crate::commands::ask_routing::build_command_corpus();
        if let Some(answer) = crate::commands::ask_routing::build_command_discovery_answer(
            &discovery_intent,
            q,
            &corpus,
        ) {
            println!(
                "{}",
                "Command-discovery query resolved via live CLI metadata."
                    .if_supports_color(Stream::Stdout, |s| s.cyan())
            );
            println!("\n{answer}");
            return Ok(true);
        }
        // Low confidence: no corpus entry scored above zero. Fall through to
        // semantic/LLM routing rather than answering with nothing useful.
    }

    Ok(false)
}

/// The window of the model that is asked. A list can lead to the local model
/// where nothing else names one and the resolved backend reads Gemini.
fn context_window(config: &Config, backend: Option<Backend>, resolved: Backend) -> usize {
    let listed_local_only = || {
        backend.is_none()
            && crate::commands::ask::listed_providers(config)
                .is_some_and(|entries| entries.iter().all(|e| e.backend == Provider::Local))
    };
    if resolved == Backend::Gemini && !listed_local_only() {
        config.gemini.context_window
    } else {
        config.local_model.context_window
    }
}

fn validate_backend_configured(
    config: &Config,
    backend: Option<Backend>,
    resolved_backend: Backend,
) -> Result<()> {
    if backend == Some(Backend::Local)
        && matches!(
            crate::local_model::egress::machine_answers(),
            Some(AnswersMode::Cloud { .. })
        )
    {
        return Err(miette::miette!(
            "This machine is set to cloud answers and names no local model. See `ledgerful config models`."
        ));
    }
    match resolved_backend {
        Backend::Gemini => {
            let has_gemini_key =
                crate::config::model::credentials::gemini_api_key(config.gemini.api_key.as_deref())
                    .is_some();

            // With a backup, a missing key is a reason to ask it.
            // An entry of the list can bring the only address or model there is.
            if backend.is_none()
                && (crate::commands::ask::listed_local_address(config)
                    || crate::commands::ask::listed_cloud_ready(config))
            {
                return Ok(());
            }

            if !has_gemini_key && crate::local_model::egress::machine_backup().is_none() {
                // Without a choice Gemini is only the last resort.
                return Err(if crate::local_model::egress::machine_answers().is_some() {
                    miette::miette!(
                        "This machine is set to Gemini, but GEMINI_API_KEY is not set. Set it, or choose another model with `ledgerful config models`."
                    )
                } else if crate::local_model::CloudPolicy::from_env().is_forbidden() {
                    miette::miette!(
                        "No model is set up to answer. Choose one with `ledgerful config models`."
                    )
                } else if let Some(entries) =
                    crate::commands::ask::listed_providers(config).filter(|_| backend.is_none())
                {
                    let names: Vec<String> = entries
                        .iter()
                        .map(|entry| crate::commands::ask::listed_name(config, entry))
                        .collect();
                    miette::miette!(
                        "No model of the project's provider list is set up to answer ({}). Set the missing key or address, or choose a model with `ledgerful config models`.",
                        names.join("; ")
                    )
                } else {
                    miette::miette!(
                        "No model is set up to answer. Choose one with `ledgerful config models`, or set GEMINI_API_KEY."
                    )
                });
            }
        }
        Backend::Local | Backend::OllamaCloud | Backend::OpenRouter => {
            if !crate::local_model::client::is_configured(&config.local_model) {
                if backend == Some(Backend::Local)
                    && crate::commands::ask::listed_local_address(config)
                {
                    return Ok(());
                }
                // 0073: under Forbidden, cloud-only credentials do not count as
                // configured — return the structured opt-in-bearing error so
                // MCP clients see cloud_policy_forbidden + ALLOW_CLOUD guidance.
                if crate::local_model::CloudPolicy::from_env().is_forbidden() {
                    return Err(miette::miette!(
                        "{}",
                        crate::local_model::cloud_policy_forbidden_error(
                            "local model required; cloud keys are ignored under Forbidden"
                        )
                    ));
                }
                // The entry of a provider list can bring its own address and key.
                let named = match backend {
                    Some(Backend::OllamaCloud) => Some(Provider::OllamaCloud),
                    Some(Backend::OpenRouter) => Some(Provider::OpenRouter),
                    _ => None,
                };
                let listed = &config.ask.providers.priority;
                if named.is_some_and(|named| listed.iter().any(|e| e.backend == named)) {
                    return Ok(());
                }
                if let Some(missing) =
                    crate::local_model::client::named_cloud_without_key(&config.local_model)
                {
                    return Err(miette::miette!("{missing}"));
                }
                if let Some(Backend::Gemini) = backend {
                    return Err(miette::miette!(
                        "Gemini API key missing and no local model is configured. Please configure either Gemini or a local model (Ollama/llama.cpp)."
                    ));
                } else if let Some(AnswersMode::Cloud { provider, .. }) =
                    crate::local_model::egress::machine_answers()
                {
                    return Err(miette::miette!(
                        "This machine is set to {} for answers, but its key or settings are missing. Set them, or choose another model with `ledgerful config models`.",
                        provider.display_name()
                    ));
                } else {
                    return Err(miette::miette!(
                        "No local model is set up. Name one with `ledgerful config models --answers local --url \"<address>\"`."
                    ));
                }
            }

            if let Some(Backend::Gemini) = backend {
                // Another provider must not answer in Gemini's place.
                if config.ask.providers.priority.is_empty()
                    && crate::local_model::client::configured_local_url(&config.local_model)
                        .is_empty()
                {
                    return Err(miette::miette!(
                        "Gemini API key missing and no local model is configured. Set GEMINI_API_KEY, or name another --backend."
                    ));
                }
                eprintln!(
                    "{}",
                    "Gemini API key missing — falling back to local model."
                        .if_supports_color(Stream::Stderr, |s| s.yellow())
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::config::model::Config;

    #[test]
    fn execute_ask_charges_review_diff_before_packet_truncation() {
        let src = include_str!("execute.rs");
        let production = src.split("#[cfg(test)]").next().expect("production");
        let start = production.find("fn execute_ask(").expect("execute_ask");
        let rest = &production[start..];
        let end = rest[1..]
            .find(
                "
fn ",
            )
            .map_or(rest.len(), |i| i + 1);
        let body = &rest[..end];
        let diff_at = body.find("review_diff_for_ask(").expect("diff call");
        let trunc_at = body.find("truncate_for_context(").expect("truncate call");
        assert!(diff_at < trunc_at, "diff must be computed first");
        assert!(body.contains("packet_target_after_diff("));
        assert!(body.contains("truncate_for_context(packet_target)"));
        assert!(!body.contains("truncate_for_context(char_limit)"));

        let fstart = production.find("fn review_diff_for_ask(").expect("helper");
        let fbody = &production[fstart..];
        let fend = fbody[1..]
            .find(
                "
fn ",
            )
            .map_or(fbody.len(), |i| i + 1);
        let fbody = &fbody[..fend];
        assert!(fbody.contains("assemble_review_diff("));
        assert!(!fbody.contains("parts.join"));
    }

    #[test]
    fn execute_ask_passes_gemini_mode_into_build_system_prompt() {
        let src = include_str!("execute.rs");
        let production = src.split("#[cfg(test)]").next().expect("production");
        assert!(
            production.contains("build_system_prompt(mode)"),
            "non-global Ask must pass GeminiMode into build_system_prompt"
        );
        assert!(
            !production.contains("get_system_prompt"),
            "string mapper get_system_prompt must stay deleted"
        );
    }

    #[test]
    fn ask_completion_options_are_bounded() {
        let options = crate::commands::ask::ask_completion_options();
        assert_eq!(options.max_tokens, 1024);
        assert!(options.max_tokens < Config::default().local_model.context_window);
    }

    #[test]
    fn ask_gather_and_ask_complete_are_the_only_ask_spans() {
        let src = include_str!("execute.rs");
        let mut names = std::collections::BTreeSet::new();
        let needle = "stage_span!(\"";
        let mut rest = src;
        while let Some(i) = rest.find(needle) {
            let after = &rest[i + needle.len()..];
            if let Some(end) = after.find('"') {
                names.insert(after[..end].to_string());
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
        let expected: std::collections::BTreeSet<String> = ["ask_gather", "ask_complete"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(names, expected, "ask stage_span names: {names:?}");
        let gather_at = src
            .find("stage_span!(\"ask_gather\")")
            .expect("ask_gather span");
        assert!(
            src[gather_at..].contains("gather_impact_and_bridge"),
            "ask_gather must wrap gather_impact_and_bridge"
        );
        assert!(
            src[gather_at..].contains("gather_semantic_and_kg"),
            "ask_gather must wrap gather_semantic_and_kg"
        );
        let complete_at = src
            .find("stage_span!(\"ask_complete\")")
            .expect("ask_complete span");
        let priority_at = src[complete_at..]
            .find("providers.priority")
            .expect("priority check after ask_complete");
        assert!(
            priority_at > 0,
            "ask_complete must be entered before providers.priority"
        );
        let empty_at = src
            .find("Note: no retrieved snippets for this query.")
            .expect("empty-snippets return");
        let skip_guard = src[..empty_at].rfind("gather_skipped_trivial");
        assert!(
            skip_guard.is_some(),
            "empty-snippets return must be guarded by gather_skipped_trivial"
        );
    }

    /// 0073 Codex R1 P2: Forbidden + cloud-only credentials must surface
    /// `cloud_policy_forbidden` (not the generic "not configured" message).
    #[test]
    #[serial_test::serial(env)]
    fn forbidden_cloud_only_returns_structured_policy_error() {
        mod env_guard {
            include!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/common/env_guard.rs"
            ));
        }
        use crate::local_model::cloud_policy::{
            CLOUD_POLICY_ENV, CLOUD_POLICY_FORBIDDEN_CODE, CLOUD_POLICY_FORBIDDEN_VALUE,
            MCP_ALLOW_CLOUD_EGRESS_ENV,
        };
        use env_guard::TempEnv;

        // Isolate from ambient keys / repo .env.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        if let Ok(tmp) = std::env::temp_dir().canonicalize() {
            let _ = std::env::set_current_dir(tmp);
        }
        let _pol = TempEnv::set(CLOUD_POLICY_ENV, CLOUD_POLICY_FORBIDDEN_VALUE);
        let _allow = TempEnv::remove(MCP_ALLOW_CLOUD_EGRESS_ENV);
        let _or = TempEnv::set("OPENROUTER_API_KEY", "sk-or-v1-test-not-real");
        let _gem = TempEnv::set("GEMINI_API_KEY", "test-gemini-key-not-real");

        let mut config = Config::default();
        config.local_model.base_url.clear();
        config.local_model.generation_url = None;
        config.local_model.ollama_cloud_url = Some("https://api.ollama.com".to_string());
        config.local_model.ollama_cloud_api_key = Some("ollama-key".to_string());
        config.local_model.ollama_cloud_model = Some("model:cloud".to_string());

        assert!(
            !crate::local_model::client::is_configured(&config.local_model),
            "cloud keys must not count as configured under Forbidden"
        );
        assert!(crate::local_model::CloudPolicy::from_env().is_forbidden());

        // Mirror the execute_ask branch: Forbidden + !is_configured → structured error.
        let err = crate::local_model::cloud_policy_forbidden_error(
            "local model required; cloud keys are ignored under Forbidden",
        );
        assert!(err.contains(CLOUD_POLICY_FORBIDDEN_CODE));
        assert!(err.contains(MCP_ALLOW_CLOUD_EGRESS_ENV));
    }

    /// 0776: a local model that only the project's list names is accepted by
    /// plain `ask` and by `--backend local`, and the question fits its window.
    #[test]
    #[serial_test::serial(env)]
    fn a_local_model_only_in_the_list_is_accepted_and_sizes_the_question() {
        mod env_guard {
            include!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/common/env_guard.rs"
            ));
        }
        use super::{context_window, validate_backend_configured};
        use crate::commands::ask::Backend;
        use crate::config::model::{Provider, ProviderEntry};
        use env_guard::TempEnv;

        let _env: Vec<TempEnv> = [
            "GEMINI_API_KEY",
            "OPENROUTER_API_KEY",
            "OLLAMA_API_KEY",
            "OLLAMA_CLOUD_API_KEY",
            "LEDGERFUL_CLOUD_POLICY",
            "LEDGERFUL_NO_NETWORK",
            "LEDGERFUL_ASK_PROVIDER_1",
            "LEDGERFUL_ASK_PROVIDER_2",
        ]
        .into_iter()
        .map(TempEnv::remove)
        .collect();
        let mut config = Config::default();
        config.local_model.base_url.clear();
        config.local_model.generation_url = None;
        config.local_model.context_window = 1_111;
        config.gemini.context_window = 9_999;
        assert_eq!(context_window(&config, None, Backend::Gemini), 9_999);

        config.ask.providers.priority = vec![ProviderEntry {
            backend: Provider::Local,
            model: None,
            timeout_secs: None,
            api_key_env: None,
            base_url: Some("http://127.0.0.1:9".to_string()),
        }];
        assert!(validate_backend_configured(&config, None, Backend::Gemini).is_ok());
        assert!(validate_backend_configured(&config, Some(Backend::Local), Backend::Local).is_ok());
        assert_eq!(context_window(&config, None, Backend::Gemini), 1_111);
        let gemini = Some(Backend::Gemini);
        assert_eq!(context_window(&config, gemini, Backend::Gemini), 9_999);

        // Without an address there is nothing to ask.
        config.ask.providers.priority[0].base_url = None;
        assert!(
            validate_backend_configured(&config, Some(Backend::Local), Backend::Local).is_err()
        );

        // A list that leads nowhere names its services.
        config.ask.providers.priority.insert(
            0,
            ProviderEntry {
                backend: Provider::OpenRouter,
                model: None,
                timeout_secs: None,
                api_key_env: None,
                base_url: None,
            },
        );
        assert_eq!(context_window(&config, None, Backend::Gemini), 9_999);
        let error = validate_backend_configured(&config, None, Backend::Gemini)
            .expect_err("no key and no address")
            .to_string();
        assert!(error.contains("(OpenRouter; Local, not set up)"), "{error}");

        // A cloud entry that brings its own model is set up.
        config.local_model.ollama_cloud_url = Some("https://ollama.com".to_string());
        config.local_model.ollama_cloud_api_key = Some("test-key".to_string());
        config.local_model.ollama_cloud_model = None;
        config.ask.providers.priority[0].backend = Provider::OllamaCloud;
        assert!(validate_backend_configured(&config, None, Backend::Gemini).is_err());
        config.ask.providers.priority[0].model = Some("  ".to_string());
        assert!(validate_backend_configured(&config, None, Backend::Gemini).is_err());
        config.ask.providers.priority[0].model = Some("m1".to_string());
        assert!(validate_backend_configured(&config, None, Backend::Gemini).is_ok());
        let _forbidden = TempEnv::set("LEDGERFUL_CLOUD_POLICY", "forbidden");
        assert!(validate_backend_configured(&config, None, Backend::Gemini).is_err());
    }
}
