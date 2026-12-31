use serde_json::Value;
use std::path::Path;

use crate::state::damaged_database::Look;

use super::envelope::{error_response, json_response, json_stdout_response, text_response};
use super::spawn::{
    MCP_ASK_CHILD_TIMEOUT_FLAG, MCP_ASK_CHILD_TIMEOUT_SECS, MCP_TOOL_TIMEOUT_SECS,
    run_ledgerful_tool,
};

pub(super) fn handle_architecture_propose(params: Value, proposal_cwd: &Path) -> Value {
    use crate::commands::architecture::proposal::{InvalidProposal, ProposalRequest, evaluate};

    if !params.is_object() {
        return error_response(InvalidProposal);
    }
    let Ok(request) = serde_json::from_value::<ProposalRequest>(params) else {
        return error_response(InvalidProposal);
    };
    match evaluate(request, proposal_cwd) {
        Ok(packet) => json_response(&packet),
        Err(error) => error_response(error),
    }
}

/// Resolve and migrate state where ordinary CLI startup would have done so.
/// Existing tools without a Git worktree still use their cwd fallback, where
/// ordinary startup skipped the migration. Call after argument checks.
fn stateful_tool_layout() -> miette::Result<crate::state::layout::Layout> {
    use crate::state::layout::{
        LEDGERFUL_STATE_DIR_ENV, StateDirOrigin, get_layout_or_cwd_with_state_origin,
        get_layout_with_state_origin,
    };

    let (layout, origin) = if std::env::var(LEDGERFUL_STATE_DIR_ENV).is_ok() {
        get_layout_with_state_origin()?
    } else {
        get_layout_or_cwd_with_state_origin()?
    };
    if origin != StateDirOrigin::CwdFallback {
        crate::cli::dispatch::migrate_startup_layout(&layout)?;
    }
    Ok(layout)
}

pub(super) fn handle_change_context(params: Value) -> Value {
    use crate::commands::change_context::{
        ChangeContextDetail, ChangeContextOpts, DEFAULT_MAX_FILES, build_change_context,
        open_storage_for_change_context, storage_unavailable_reason,
    };

    let detail = match params["detail"].as_str() {
        Some(s) => match ChangeContextDetail::parse(s) {
            Ok(d) => d,
            Err(e) => return error_response(format!("{e}")),
        },
        None => ChangeContextDetail::Minimal,
    };
    let max_files = params["max_files"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_FILES)
        .max(1);
    let base_ref = params["base_ref"].as_str().map(|s| s.to_string());
    let blast_depth = params["blast_depth"].as_u64().map(|n| n as u32);
    let paths: Vec<String> = params["paths"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let include_governance = params["include_governance"].as_bool().unwrap_or(false);

    if !paths.is_empty() && base_ref.is_some() {
        return error_response("paths and base_ref are mutually exclusive");
    }

    let opts = ChangeContextOpts {
        detail,
        max_files,
        base_ref,
        blast_depth,
        paths,
        include_governance,
        ..ChangeContextOpts::default()
    };

    let layout = match stateful_tool_layout() {
        Ok(l) => l,
        Err(e) => return error_response(format!("Failed to get layout: {}", e)),
    };
    let mut config = match crate::config::load_config(&layout) {
        Ok(c) => c,
        Err(e) => return error_response(format!("Failed to load config: {e}")),
    };
    crate::impact::budget::apply_resolved_history_budget(&mut config, None);
    crate::impact::budget::apply_resolved_prospective_budget(&mut config, None);
    // Soft-open (B6): prefer true RO when ledger.db exists so pure-RO MCP works.
    let storage = match open_storage_for_change_context(&layout) {
        Ok(s) => s,
        Err((e, class)) => {
            return error_response(with_damage_advice(
                format!(
                    "Failed to open storage ({class:?}): {}",
                    storage_unavailable_reason(&e, class)
                ),
                &e,
                &layout,
            ));
        }
    };

    let packet = match build_change_context(&opts, &layout, &storage, &config) {
        Ok(p) => p,
        Err(e) => {
            let _ = storage.shutdown();
            return error_response(with_damage_advice(
                format!("change_context failed: {e}"),
                &e,
                &layout,
            ));
        }
    };
    let _ = storage.shutdown();
    json_response(&packet)
}

pub(super) fn handle_ledger_status(_params: Value) -> Value {
    let layout = match stateful_tool_layout() {
        Ok(l) => l,
        Err(e) => return error_response(format!("Failed to get layout: {}", e)),
    };
    let mut storage =
        match crate::state::storage::StorageManager::open_read_only_sqlite_only(&layout) {
            Ok(s) => s,
            Err(e) => {
                return error_response(with_damage_advice(
                    format!("Failed to open storage: {e}"),
                    &e,
                    &layout,
                ));
            }
        };
    let config = match crate::commands::helpers::load_ledger_config(&layout) {
        Ok(c) => c,
        Err(e) => return error_response(format!("Failed to load ledger config: {}", e)),
    };

    let state = layout.state_subdir();
    let mut status = {
        let tx_mgr =
            crate::ledger::TransactionManager::new(&mut storage, layout.root.into(), config);
        ledger_status_object(tx_mgr.get_all_pending(), tx_mgr.get_all_unaudited())
    };
    let look = if status.get("degraded").is_some() {
        Look::Whole
    } else {
        Look::FirstRow
    };
    if let Some((_, advice)) = crate::state::damaged_database::unreadable_ledger_table(
        storage.get_connection(),
        state.as_std_path(),
        look,
    ) {
        status["help"] = Value::String(advice);
    }
    json_response(&status)
}

/// The handlers pass text, so the advice for a damaged database is added to it
/// (0871).
fn with_damage_advice(
    message: String,
    error: &miette::Report,
    layout: &crate::state::layout::Layout,
) -> String {
    let state = layout.state_subdir();
    match crate::state::damaged_database::damaged_database_help_in(error, state.as_std_path()) {
        Some(help) => format!("{message}\nhelp: {help}"),
        None => message,
    }
}

/// Inner MCP `ledger_status` object (serialized into `content[0].text`).
/// Load failures keep existing keys and add `degraded` + sorted `warnings`.
pub(super) fn ledger_status_object<E: std::fmt::Display>(
    pending: Result<Vec<crate::ledger::types::Transaction>, E>,
    unaudited: Result<Vec<crate::ledger::types::Transaction>, E>,
) -> Value {
    // A count that could not be read is `null` (0871).
    let mut warnings = Vec::new();
    let pending = match pending {
        Ok(v) => Some(v),
        Err(e) => {
            warnings.push(format!("failed to load pending transactions: {e}"));
            None
        }
    };
    let unaudited = match unaudited {
        Ok(v) => Some(v),
        Err(e) => {
            warnings.push(format!("failed to load unaudited drift: {e}"));
            None
        }
    };
    warnings.sort();

    let mut status = serde_json::json!({
        "pending": pending.as_ref().map(Vec::len),
        "unaudited_drift": unaudited.as_ref().map(Vec::len),
        "active_tx": pending.iter().flatten().map(|t| {
            serde_json::json!({
                "tx_id": t.tx_id,
                "entity": t.entity,
                "category": format!("{:?}", t.category),
                "started_at": t.started_at
            })
        }).collect::<Vec<_>>(),
        "unaudited_file_count": unaudited
            .as_ref()
            .map(|rows| rows.iter().map(|u| u.drift_count as usize).sum::<usize>())
    });

    if !warnings.is_empty() {
        status["degraded"] = Value::Bool(true);
        status["warnings"] = Value::Array(warnings.into_iter().map(Value::String).collect());
    }
    status
}

pub(super) fn handle_hotspots(params: Value) -> Value {
    let limit = params["limit"].as_u64().unwrap_or(10) as usize;
    let layout = match stateful_tool_layout() {
        Ok(l) => l,
        Err(e) => return error_response(format!("Failed to get layout: {}", e)),
    };
    let config = match crate::config::load_config(&layout) {
        Ok(c) => c,
        Err(e) => return error_response(format!("Failed to load config: {e}")),
    };
    let current_dir = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => return error_response(format!("Failed to get current dir: {}", e)),
    };
    let repo = match crate::git::repo::open_repo(&current_dir) {
        Ok(r) => r,
        Err(e) => return error_response(format!("Failed to open repo: {}", e)),
    };
    let storage = match crate::state::storage::StorageManager::open_read_only_sqlite_only(&layout) {
        Ok(s) => s,
        Err(e) => return error_response(format!("Failed to open storage: {}", e)),
    };

    let mut config = config;
    crate::impact::budget::apply_resolved_history_budget(&mut config, None);
    let history_provider = crate::impact::temporal::GixHistoryProvider::new(&repo);
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let query = crate::impact::hotspots::HotspotQuery {
        limit,
        commits: config.hotspots.max_commits,
        decay_half_life: config.hotspots.decay_half_life,
        budget: Some(crate::impact::budget::AnalysisBudget::from_secs(
            config.hotspots.history_budget_secs,
            cancel,
        )),
        ..Default::default()
    };

    let hotspots = match crate::impact::hotspots::calculate_hotspots_detailed(
        &storage,
        &history_provider,
        &query,
    ) {
        Ok(calc) => {
            crate::impact::budget::warn_history_truncated(
                "mcp.hotspots",
                calc.walk_stop,
                calc.commits_walked,
                query.commits,
            );
            Ok(calc.hotspots)
        }
        Err(e) => Err(e),
    };
    hotspots_from_calc(hotspots)
}

pub(super) fn hotspots_from_calc<E: std::fmt::Display>(
    result: Result<Vec<crate::impact::packet::Hotspot>, E>,
) -> Value {
    match result {
        Ok(h) => json_response(&h),
        Err(e) => error_response(format!("Failed to calculate hotspots: {e}")),
    }
}

pub(super) fn handle_scan(_params: Value) -> Value {
    let out = match run_ledgerful_tool(["scan", "--impact", "--json"]) {
        Ok(o) => o,
        Err(e) => return error_response(&e),
    };

    if !out.status.success() {
        return error_response(String::from_utf8_lossy(&out.stderr));
    }

    json_stdout_response("scan", &out.stdout)
}

/// Build CLI args for MCP `search` (RT-A4: `--` before the untrusted query).
/// 0134: pass `--auto-index` so MCP search refreshes when the index is stale
/// (staleness path; empty `document_count==0` rebuild remains inside CLI).
pub(super) fn build_search_args<'a>(query: &'a str, limit: &'a str) -> Vec<&'a str> {
    vec![
        "search",
        "--json",
        "--auto-index",
        "--limit",
        limit,
        "--",
        query,
    ]
}

pub(super) fn handle_search(params: Value) -> Value {
    let query = params["query"].as_str().unwrap_or_default();
    let limit = params["limit"].as_u64().unwrap_or(50).to_string();

    // RT-A4: `--` separator prevents a query starting with `-` / `--flag`
    // from being parsed as a search CLI option (same confused-deputy class as ask).
    let out = match run_ledgerful_tool(build_search_args(query, &limit)) {
        Ok(o) => o,
        Err(e) => return error_response(&e),
    };

    if !out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        return error_response(format!("Search failed: {}\n{}", stdout, stderr));
    }
    json_stdout_response("search", &out.stdout)
}

pub(super) fn handle_ledger_search(params: Value) -> Value {
    let query = params["query"].as_str().unwrap_or("");
    let days = params["days"].as_u64().unwrap_or(30) as u32;
    let include_rollback = params["include_rollback"].as_bool().unwrap_or(false);
    let layout = match stateful_tool_layout() {
        Ok(l) => l,
        Err(e) => return error_response(format!("Failed to get layout: {}", e)),
    };
    let mut storage =
        match crate::state::storage::StorageManager::open_read_only_sqlite_only(&layout) {
            Ok(s) => s,
            Err(e) => return error_response(format!("Failed to open storage: {}", e)),
        };
    let db = crate::ledger::db::LedgerDb::new(storage.get_connection_mut());
    let results = match db.search_ledger(
        query,
        None,
        Some(days.into()),
        false,
        Some(50),
        0,
        include_rollback,
    ) {
        Ok(r) => r,
        Err(e) => return error_response(format!("Ledger search failed: {}", e)),
    };
    let labeled = crate::ledger::reason::labeled_search_items(&results);
    json_response(&labeled)
}

pub(super) fn handle_ask(params: Value) -> Value {
    let query = params["query"].as_str().unwrap_or_default();

    // Security gate: the MCP `ask` tool forces --backend local by default so
    // an autonomous agent cannot silently route untrusted repo content to a
    // cloud provider via a configured default backend (0031 confused-deputy
    // mitigation). The gate is read from an ENVIRONMENT VARIABLE (host-level),
    // NOT from repo-local config — a malicious repo could otherwise set the
    // flag in its own .ledgerful/config.toml.
    //
    // Track 0073: --backend local alone only reorders the provider chain;
    // zero cloud is enforced by LEDGERFUL_CLOUD_POLICY=forbidden on the child
    // spawn (see run_ledgerful_tool / mcp_tool_spawn_env), not by the flag alone.
    let allow_cloud = crate::local_model::cloud_policy::mcp_allow_cloud_egress_from_env();

    let args = build_ask_args(query, allow_cloud);
    let out = match run_ledgerful_tool(args) {
        Ok(o) => o,
        Err(e) => return error_response(&e),
    };

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        return error_response(format!("Ask failed: {}\n{}", stdout, stderr));
    }
    // Remove ansi codes if present, but for now just return text
    text_response(&stdout)
}

pub(super) fn build_ask_args(query: &str, allow_cloud: bool) -> Vec<&str> {
    // 0158 M4: pass child --timeout under parent MCP_TOOL_TIMEOUT_SECS so
    // ledgerful timeout messaging surfaces before the generic 120s kill.
    const {
        assert!(MCP_ASK_CHILD_TIMEOUT_SECS < MCP_TOOL_TIMEOUT_SECS);
    }
    if allow_cloud {
        vec!["ask", "--timeout", MCP_ASK_CHILD_TIMEOUT_FLAG, "--", query]
    } else {
        // Force local backend so an autonomous agent cannot silently route
        // untrusted repository content to a cloud provider via a configured
        // default backend (0031 confused-deputy mitigation). The `--` separator
        // prevents a malicious query starting with `--backend cloud` from
        // overriding the forced local backend.
        vec![
            "ask",
            "--backend",
            "local",
            "--timeout",
            MCP_ASK_CHILD_TIMEOUT_FLAG,
            "--",
            query,
        ]
    }
}

pub(super) fn handle_endpoints_changed(_params: Value) -> Value {
    let out = match run_ledgerful_tool(["endpoints", "--changed", "--json"]) {
        Ok(o) => o,
        Err(e) => return error_response(&e),
    };

    if !out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        return error_response(format!("Endpoints failed: {}\n{}", stdout, stderr));
    }
    json_stdout_response("endpoints_changed", &out.stdout)
}

pub(super) fn handle_security_boundaries(_params: Value) -> Value {
    let out = match run_ledgerful_tool(["security", "boundaries", "--json"]) {
        Ok(o) => o,
        Err(e) => return error_response(&e),
    };

    if !out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        return error_response(format!(
            "Security boundaries failed: {}\n{}",
            stdout, stderr
        ));
    }
    json_stdout_response("security_boundaries", &out.stdout)
}

pub(super) fn handle_dead_code(params: Value) -> Value {
    let limit = params["limit"].as_u64().unwrap_or(50) as usize;
    let layout = match stateful_tool_layout() {
        Ok(l) => l,
        Err(e) => return error_response(format!("Failed to get layout: {}", e)),
    };
    let config = crate::config::load_config(&layout).unwrap_or_default();
    let storage = match crate::state::storage::StorageManager::open_read_only(&layout) {
        Ok(s) => s,
        Err(e) => return error_response(format!("Failed to open storage: {}", e)),
    };
    match dead_code_response(&storage, &config, layout.root.as_std_path(), limit) {
        Ok(response) => response,
        Err(e) => error_response(format!("Dead code scan failed: {}", e)),
    }
}

/// The findings array, and a second text block unless the call graph they rest
/// on is complete.
pub(super) fn dead_code_response(
    storage: &crate::state::storage::StorageManager,
    config: &crate::config::model::Config,
    root: &Path,
    limit: usize,
) -> miette::Result<Value> {
    use crate::index::call_graph::{CallGraphState, call_graph_state};
    let mut scorer = crate::impact::analysis::dead_code::ConfidenceScorer::new(
        storage,
        &config.dead_code,
        root,
        false,
    )
    .with_path_include(true, true);
    scorer.precompute()?;

    let state = match call_graph_state(storage.get_connection())? {
        CallGraphState::Complete => None,
        CallGraphState::Incomplete => Some("incomplete"),
        CallGraphState::NeverBuilt => Some("neverBuilt"),
    };
    let mut response = json_response(&scorer.scan_repo(limit)?);
    if let (Some(state), Some(content)) = (state, response["content"].as_array_mut()) {
        content.push(serde_json::json!({
            "type": "text",
            "text": format!(
                "callGraphState: {state}. Callers may be missing, so live code can be listed as dead. `ledgerful index --incremental` rebuilds the call graph."
            ),
        }));
    }
    if crate::index::test_links::are_missing(storage.get_connection())
        && let Some(content) = response["content"].as_array_mut()
    {
        content.push(serde_json::json!({
            "type": "text",
            "text": "testLinksMissing: true. Links to tests may be missing, so tested code can be listed as untested. `ledgerful index --incremental` rebuilds them.",
        }));
    }
    Ok(response)
}

pub(super) fn handle_verify_plan(_params: Value) -> Value {
    let layout = match stateful_tool_layout() {
        Ok(l) => l,
        Err(e) => return error_response(format!("Failed to get layout: {}", e)),
    };
    let config = crate::config::load_config(&layout).unwrap_or_default();
    let rules = crate::policy::load::load_rules(&layout).unwrap_or_default();

    let out = match run_ledgerful_tool(["scan", "--impact", "--json", "--no-save"]) {
        Ok(o) => o,
        Err(e) => return error_response(&e),
    };

    if !out.status.success() {
        return error_response(String::from_utf8_lossy(&out.stderr));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let packet: crate::impact::packet::ImpactPacket = match serde_json::from_str(&text) {
        Ok(p) => p,
        Err(_) => return error_response("Failed to parse scan output"),
    };

    let profile = crate::platform::repository::detect_repository(layout.root.as_std_path());
    let plan = crate::verify::plan::build_plan(
        &packet,
        &rules,
        &[],
        &config.verify,
        &profile,
        layout.root.as_std_path(),
    );
    json_response(&build_verify_plan_preview(&plan))
}

/// Typed preview wrapper. Flattens the existing plan and adds execution assurance.
/// Does not run verification commands.
#[derive(serde::Serialize)]
pub struct VerifyPlanPreviewJson<'a> {
    #[serde(flatten)]
    plan: &'a crate::verify::plan::VerificationPlan,
    #[serde(rename = "executionAssurance")]
    execution_assurance: crate::verify::assurance::ExecutionAssuranceJson,
}

pub fn build_verify_plan_preview(
    plan: &crate::verify::plan::VerificationPlan,
) -> VerifyPlanPreviewJson<'_> {
    let execution_assurance = crate::verify::assurance::build_execution_assurance(
        crate::verify::assurance::AssuranceInputs {
            planned_steps: &plan.steps,
            results: &[],
            plan_source: plan.source.clone(),
            manual_requested: false,
            preview: true,
            refused: plan.refused,
        },
    );
    VerifyPlanPreviewJson {
        plan,
        execution_assurance,
    }
}

pub fn frame_verify_plan_preview(plan: &crate::verify::plan::VerificationPlan) -> Value {
    json_response(&build_verify_plan_preview(plan))
}
