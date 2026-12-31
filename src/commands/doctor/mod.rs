mod binary_currency;
pub(crate) mod binary_latest;
pub(crate) mod checks;
mod fix;
mod remediation;

pub(crate) use crate::doctor::finding;

pub use crate::git::repo::{sha_prefix_equal, shorten_sha_for_display};
pub use crate::platform::is_ledgerful_engine_worktree;
pub use crate::platform::worktree_package_version;
pub use binary_currency::{
    BINARY_BEHIND_TREE_CODE, BINARY_BEHIND_TREE_REMEDIATION, BinaryCurrencyLag,
    build_binary_behind_tree_finding, classify_binary_currency, compose_binary_currency_message,
    probe_binary_currency,
};
pub use finding::{
    DoctorCategory, DoctorFinding, DoctorSeverity, DoctorSummary, NOT_REQUIRED_FOR_READY,
    READY_FOR_PUBLISH_MEANS, READY_SCOPE_HUMAN_LINE, SessionPriority, dashboard_failures,
    ready_for_publish, summarize,
};
pub(crate) use finding::{
    is_action_critical, is_hygiene, is_observe_signing_later_code, split_doctor_warns,
};
pub(crate) use fix::{
    annotate_config_write_refusal, apply_doctor_fix, format_fix_plan_lines, plan_doctor_fix,
};
pub use remediation::{
    ContentHashDriftInputs, GraphAgeInputs, GraphIndexHealth, SearchDocsClassification,
    build_graph_content_stale_finding, build_graph_drift_check_failed_finding,
    build_graph_refresh_required_finding, build_search_empty_finding, build_sig_pin_finding,
    build_sig_version_finding, build_surfaces_gated_finding, classify_graph_index_health,
    classify_search_document_count, graph_content_stale_index_health_line,
    graph_current_empty_cozo_index_health_line, graph_current_populated_index_health_line,
    graph_drift_check_failed_index_health_line, graph_refresh_required_index_health_line,
    search_empty_index_health_line, search_ok_index_health_line,
};

use crate::output::human::print_doctor_report;
use crate::platform::{PathKind, check_tools, classify_path, current_platform, detect_shell};
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use crate::state::storage::ledger::count_entries_below_sig_version;
use chrono::Utc;
use miette::{IntoDiagnostic, Result};
use owo_colors::{OwoColorize, Stream, Style};
use serde_json::json;
use std::env;

/// Soft-pin warning when `intent.trusted_public_keys` is empty (0072 / 0100 DoD-3).
/// Shares vocabulary with [`crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey`]:
/// "unknown key", pin, trusted / trusted_public_keys.
/// Message text only (no severity prefix) — severity lives on [`DoctorFinding`].
pub const SIG_PIN_WARNING: &str = "no intent.trusted_public_keys pinned; crypto-valid signatures report VALID (unknown key). Pin keys after init or re-sign.";

/// 0262 barrel: `doctor/tests.rs` reaches these via `super::*`.
#[allow(unused_imports)]
pub(crate) use crate::scip::presence::{collect_scip_findings, skip_scip_rel_path};
#[cfg(test)]
pub(crate) use checks::lifecycle::collect_legacy_migration_findings;
pub(crate) use checks::lifecycle::split_brain_ledger_finding;
#[cfg(test)]
pub(crate) use checks::lifecycle::split_brain_ledger_warning;
#[cfg(test)]
pub(crate) use checks::llm::is_transient_error;
pub(crate) use checks::llm::{
    BackendAvailabilityReport, ProbeResult, embedding_finding, format_active_ask_backend,
    format_embedding_backend_availability,
};
#[cfg(test)]
pub(crate) use checks::llm::{
    format_active_ask_backend_with, parse_url_host, probe_with_retry, probe_with_retry_budgeted,
};
#[cfg(test)]
pub(crate) use checks::optional::chain_checkpoint_practice_finding;

/// Options for [`execute_doctor`] (mapped from clap `DoctorArgs`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DoctorRunOpts {
    pub json: bool,
    pub apply_hook_refresh: bool,
    pub dry_run: bool,
    pub full: bool,
    pub quiet: bool,
    pub fix: bool,
    pub yes: bool,
}

/// Run doctor health checks.
///
/// When `json` is true, stdout is pure schema-v1 JSON only (no human banners,
/// sccache/SCIP/VRAM printers). Exit code is 1 iff any **block** finding.
/// `full` / `quiet` are ignored for JSON content (schema v1 full findings).
///
/// `--apply-hook-refresh` rewrites only known Ledgerful marker-bounded product
/// templates (0121). `--json` without `--dry-run` is rejected; `--json --dry-run`
/// is the isolated `hookRefreshPreview` envelope.
///
/// `--fix` pins keys / acks phantom / bumps `min_sig_version` when LOCAL rows
/// are already ≥2. Never runs `ledger re-sign --all`. Requires `--yes` or
/// `--dry-run`. Conflicts with `--apply-hook-refresh`.
///
/// Human profile (0174): `full` expands hygiene (optional/info); `quiet`
/// suppresses multi-line remediations and the VRAM footer.
pub fn execute_doctor(opts: DoctorRunOpts) -> Result<()> {
    let DoctorRunOpts {
        json,
        apply_hook_refresh,
        dry_run,
        full,
        quiet,
        fix,
        yes,
    } = opts;

    if json && apply_hook_refresh && !dry_run {
        return Err(miette::miette!(
            "doctor --json cannot be combined with --apply-hook-refresh (use --dry-run for hookRefreshPreview)"
        ));
    }
    if fix && !yes && !dry_run {
        return Err(miette::miette!("doctor --fix requires --yes or --dry-run"));
    }

    let doctor_started = std::time::Instant::now();
    let current_dir = env::current_dir().into_diagnostic()?;
    let layout = crate::commands::helpers::get_layout_or_cwd_if_not_git()?;

    if apply_hook_refresh && dry_run {
        let root = layout.root.as_path();
        let refresh = crate::commands::hook_template::refresh_product_templates_at(root, true)?;
        if json {
            crate::commands::hook_template::print_hook_refresh_preview_json(&refresh)?;
        } else {
            crate::commands::hook_template::print_hook_refresh_preview(&refresh);
        }
        return Ok(());
    }
    if apply_hook_refresh {
        let root = layout.root.as_path();
        let refresh = crate::commands::hook_template::refresh_product_templates_at(root, dry_run)?;
        crate::commands::hook_template::print_refresh_report(&refresh);
    }

    let platform = current_platform();
    let shell = detect_shell();
    let tools = check_tools();
    layout.ensure_state_dir()?;
    let storage = StorageManager::init_with_layout(&layout)?;

    let platform_str = format!("{:?}", platform);
    let shell_str = format!("{:?}", shell);
    let path_kind = classify_path(&current_dir);
    let path_kind_str = format!("{:?}", path_kind);
    let work_root_str = layout.root.to_string();
    let state_dir_str = layout.state_dir.to_string();
    let path_display = current_dir.to_string_lossy().into_owned();

    let mut findings: Vec<DoctorFinding> = Vec::new();
    if let Some(finding) = probe_binary_currency(
        layout.root.as_std_path(),
        &current_dir,
        env!("CARGO_PKG_VERSION"),
        env!("LEDGERFUL_GIT_SHA"),
    ) {
        findings.push(finding);
    }
    findings.extend(checks::tools::collect_tool_findings(&tools));

    let mut report = crate::output::human::DoctorReport {
        platform: &platform_str,
        shell: &shell_str,
        tools: &tools,
        path_display: &path_display,
        path_kind: &path_kind_str,
        work_root: &work_root_str,
        state_dir: &state_dir_str,
        is_wsl_mounted: path_kind == PathKind::WslMounted,
        embedding_model_status: "checking...".to_string(),
        embedding_model_failed: false,
        completion_model_status: "checking...".to_string(),
        native_graph_status: "checking...".to_string(),
        active_ask_backend: "checking...".to_string(),
        index_health: Vec::new(),
        target_triple: env!("TARGET"),
    };

    if let Some(f) = split_brain_ledger_finding(&layout) {
        findings.push(f);
    }
    if let Some((table, advice)) = crate::state::damaged_database::unreadable_ledger_table(
        storage.get_connection(),
        layout.state_subdir().as_std_path(),
        crate::state::damaged_database::Look::Whole,
    ) {
        findings.push(
            DoctorFinding::block(
                "ledger-unreadable",
                DoctorCategory::Lifecycle,
                format!("The ledger table {table} is missing or cannot be read"),
            )
            .with_remediation(advice),
        );
    }

    let config = match crate::config::load::load_config(&layout) {
        Ok(c) => c,
        Err(_) => {
            tracing::debug!("doctor config load failed (continuing with defaults)");
            crate::config::load::config_of_machine_alone(&layout)
        }
    };
    let mut model_config = config.local_model.clone();
    // Short ping budget so doctor stays snappy. A listening local router
    // that misses this window is `completion-not-ready`, not unreachable
    // (`ask` uses `local_model.timeout_secs`, often 300s on cold load).
    model_config.timeout_secs = 2;
    report.active_ask_backend = format_active_ask_backend(&config);
    checks::lifecycle::apply_gate_mode(&layout, &config, &mut report, &mut findings);

    let model_cfg_embed = model_config.clone();
    let local_model_for_embed = config.local_model.clone();
    // A server without a model name counts when `ask` would use it.
    let generation_configured = !config.local_model.generation_model.is_empty()
        || crate::commands::ask::asks_local_server(&config);
    // A server named only in the project's provider list is the one `ask` uses,
    // so it is the one to probe.
    let mut generation_config = model_config.clone();
    if crate::local_model::client::configured_local_url(&config.local_model).is_empty()
        && let Some(entry) = crate::commands::ask::listed_local_entry(&config)
    {
        generation_config = crate::commands::ask::entry_config(&config, &entry);
        generation_config.timeout_secs = model_config.timeout_secs;
    }
    let generation_endpoint = generation_config
        .generation_url
        .as_deref()
        .unwrap_or(&generation_config.base_url)
        .to_string();

    let embed_handle = std::thread::spawn(move || {
        format_embedding_backend_availability(&local_model_for_embed, &model_cfg_embed)
    });
    let completion_handle = if generation_configured {
        Some(std::thread::spawn(move || {
            checks::llm::probe_completion_classified(generation_config)
        }))
    } else {
        None
    };

    // 0205: GitHub Latest. Engine-only; consumer / NO_NETWORK must not spawn.
    let layout_root_std = layout.root.as_std_path();
    let engine_root: Option<&std::path::Path> = if is_ledgerful_engine_worktree(layout_root_std) {
        Some(layout_root_std)
    } else if is_ledgerful_engine_worktree(&current_dir) {
        Some(&current_dir)
    } else {
        None
    };
    let is_engine = engine_root.is_some();
    let worktree_version = engine_root.and_then(worktree_package_version);
    let worktree_head = engine_root.and_then(|root| {
        crate::git::repo::open_repo(root)
            .ok()
            .and_then(|repo| crate::git::repo::get_head_info(&repo).ok())
            .and_then(|(hash, _)| hash)
    });
    let latest_handle = if !is_engine || crate::util::network::network_disabled_from_env() {
        None
    } else {
        Some(std::thread::spawn(|| {
            binary_latest::fetch_github_latest(crate::commands::release::pins::GITHUB_API_BASE)
        }))
    };

    findings.extend(checks::index::collect_index_findings(
        &storage,
        &layout,
        &config,
        &current_dir,
        &mut report,
    )?);
    findings.extend(checks::lifecycle::collect_lifecycle_findings(
        &layout, &config, &storage,
    )?);
    findings.extend(checks::optional::collect_optional_findings(
        &config, &layout, &storage,
    ));

    let completion_readiness = apply_joined_network_probes(
        embed_handle,
        completion_handle,
        &generation_endpoint,
        &config,
        &mut report,
        &mut findings,
    );

    let running_ver = env!("CARGO_PKG_VERSION");
    let running_sha = env!("LEDGERFUL_GIT_SHA");
    let latest_class = if !is_engine {
        binary_latest::classify_github_latest(binary_latest::ClassifyLatestInput {
            is_engine: false,
            running_ver,
            running_sha,
            worktree_ver: None,
            worktree_head: None,
            latest: None,
            fetch_error: false,
        })
    } else if let Some(handle) = latest_handle {
        match handle.join() {
            Ok(Ok(published)) => {
                binary_latest::classify_github_latest(binary_latest::ClassifyLatestInput {
                    is_engine: true,
                    running_ver,
                    running_sha,
                    worktree_ver: worktree_version.as_deref(),
                    worktree_head: worktree_head.as_deref(),
                    latest: Some(&published),
                    fetch_error: false,
                })
            }
            Ok(Err(e)) => {
                tracing::debug!("GitHub Latest fetch failed (unverified): {e}");
                binary_latest::classify_github_latest(binary_latest::ClassifyLatestInput {
                    is_engine: true,
                    running_ver,
                    running_sha,
                    worktree_ver: worktree_version.as_deref(),
                    worktree_head: worktree_head.as_deref(),
                    latest: None,
                    fetch_error: true,
                })
            }
            Err(payload) => std::panic::resume_unwind(payload),
        }
    } else {
        binary_latest::classify_github_latest(binary_latest::ClassifyLatestInput {
            is_engine: true,
            running_ver,
            running_sha,
            worktree_ver: worktree_version.as_deref(),
            worktree_head: worktree_head.as_deref(),
            latest: None,
            fetch_error: true,
        })
    };
    let binary_latest::LatestClassification {
        env: github_latest_env,
        findings: latest_findings,
    } = latest_class;
    findings.extend(latest_findings);

    findings.sort_by(|a, b| {
        a.code
            .cmp(&b.code)
            .then(a.message.cmp(&b.message))
            .then(a.severity.as_str().cmp(b.severity.as_str()))
    });

    assign_session_priorities(&mut findings, &config);
    apply_acknowledgements(&mut findings, &config);

    let fix_plan = if fix {
        let pub_hex = crate::ledger::crypto::keys_dir_path()
            .ok()
            .and_then(|keys_dir| {
                crate::ledger::crypto::read_public_key_hex(&keys_dir)
                    .ok()
                    .flatten()
            });
        let v1_count = count_entries_below_sig_version(storage.get_connection(), 2).ok();
        let mut plan = plan_doctor_fix(&findings, pub_hex.as_deref(), v1_count, dry_run);
        // Classified before the dry-run / --yes branch so previews and applies
        // share one precondition. Read-only: no config-action writes here.
        annotate_config_write_refusal(&layout, &mut plan);
        Some(plan)
    } else {
        None
    };

    if let Some(plan) = fix_plan.as_ref() {
        if dry_run {
            if !json {
                for line in format_fix_plan_lines(plan) {
                    println!("{line}");
                }
            }
        } else if yes {
            let applied = apply_doctor_fix(&layout, plan)?;
            if !json {
                if applied.is_empty() {
                    println!("No --fix actions.");
                } else {
                    for line in applied {
                        println!("{line}");
                    }
                }
            }
        }
    }

    let counts = summarize(&findings);
    let split = split_doctor_warns(&findings);
    debug_assert_eq!(split.total, counts.warn);
    let summary = crate::output::human::DoctorSummaryCounts {
        block: counts.block,
        warn: counts.warn,
        info: counts.info,
    };
    let ready = ready_for_publish(&findings);

    if let Err(e) = write_doctor_results(&layout, &findings) {
        tracing::warn!("Failed to write doctor-results.json: {}", e);
    }

    if json {
        let github_latest_json = serde_json::to_value(&github_latest_env).unwrap_or_else(|e| {
            tracing::debug!("githubLatest serialize failed: {e}");
            json!({"status": "unverified", "running": "unknown", "worktree": "unknown"})
        });
        let duration_ms = doctor_started.elapsed().as_millis() as u64;
        let mut body = json!({
            "schemaVersion": 1u32,
            "readyForPublish": ready,
            "summary": {
                "block": counts.block,
                "warn": counts.warn,
                "warnAction": split.action,
                "warnOptional": split.optional,
                "info": counts.info,
            },
            "findings": findings,
            "environment": {
                "platform": platform_str,
                "shell": shell_str,
                "workRoot": work_root_str,
                "stateDir": state_dir_str,
                "pathDisplay": path_display,
                "targetTriple": env!("TARGET"),
                "binaryVersion": env!("CARGO_PKG_VERSION"),
                "buildSha": env!("LEDGERFUL_GIT_SHA"),
                "githubLatest": github_latest_json,
            },
            "durationMs": duration_ms,
            "readyForPublishScope": {
                "readyMeans": READY_FOR_PUBLISH_MEANS,
                "notRequiredForReady": NOT_REQUIRED_FOR_READY,
            },
        });
        if let Some(readiness) = completion_readiness {
            body["completionReadiness"] = json!(readiness);
        }
        if let Some(plan) = fix_plan.as_ref() {
            body["fix"] = serde_json::to_value(plan).unwrap_or_else(|_| json!(null));
        }
        let pretty = serde_json::to_string_pretty(&body).into_diagnostic()?;
        println!("{pretty}");
    } else {
        use crate::output::human::DoctorHumanProfile;
        print_doctor_report(
            &report,
            &summary,
            &findings,
            DoctorHumanProfile { full, quiet },
        );
        if !quiet {
            print_vram_section();
        }
    }

    drop(storage);

    if counts.block > 0 {
        if !json {
            eprintln!(
                "\n{} {} block finding(s). Exit 1.",
                "Doctor:".if_supports_color(Stream::Stderr, |s| s.style(Style::new().red().bold())),
                counts.block
            );
        } else {
            eprintln!("Doctor: {} block finding(s). Exit 1.", counts.block);
        }
        std::process::exit(1);
    }

    Ok(())
}

/// Derive `sessionPriority` from live gate/intent (0225) and hygiene (0295).
///
/// Signing-trio `later` only when observe AND `intent.require_signing == false`
/// AND `is_observe_signing_later_code`. Hygiene (`is_hygiene`: Warn+Optional or
/// Info any category) is `later` on observe **and** enforce. Block is always
/// `now`. Config-relative — do not persist on the sidecar.
pub(crate) fn assign_session_priorities(
    findings: &mut [DoctorFinding],
    config: &crate::config::model::Config,
) {
    let signing_later = config.gate.is_observe() && !config.intent.require_signing;
    for f in findings.iter_mut() {
        // Signing-trio later-on-observe (0225) or hygiene (0295). Combined
        // so the two Later arms are not clippy::if_same_then_else.
        let later = (signing_later && is_observe_signing_later_code(&f.code)) || is_hygiene(f);
        f.session_priority = if f.severity == DoctorSeverity::Block || !later {
            SessionPriority::Now
        } else {
            SessionPriority::Later
        };
    }
}

/// Mark findings listed in `[doctor] acknowledged_codes` (0226).
///
/// Stale acks (code present, finding absent) are inert — no GC, no extra
/// finding. Does not change `sessionPriority`.
pub(crate) fn apply_acknowledgements(
    findings: &mut [DoctorFinding],
    config: &crate::config::model::Config,
) {
    if config.doctor.acknowledged_codes.is_empty() {
        return;
    }
    for f in findings.iter_mut() {
        if config.doctor.contains(&f.code) {
            f.acknowledged = true;
        }
    }
}

/// Join embed/completion handles after local probes (0143). Lives on the
/// doctor orchestrator — not in `checks/llm.rs`.
fn apply_joined_network_probes(
    embed_handle: std::thread::JoinHandle<BackendAvailabilityReport>,
    completion_handle: Option<
        std::thread::JoinHandle<(ProbeResult<String>, checks::llm::CompletionReadiness)>,
    >,
    generation_endpoint: &str,
    config: &crate::config::model::Config,
    report: &mut crate::output::human::DoctorReport<'_>,
    findings: &mut Vec<DoctorFinding>,
) -> Option<&'static str> {
    // 0614: status lines name the origin only (no userinfo, path or query).
    let shown_endpoint = crate::local_model::egress::shown_origin(generation_endpoint);
    let avail = match embed_handle.join() {
        Ok(v) => v,
        Err(payload) => std::panic::resume_unwind(payload),
    };
    report.embedding_model_status = avail.display.clone();
    report.embedding_model_failed = avail.is_failure;
    if let Some(detail) = &avail.debug_detail {
        tracing::debug!("Full embedding model error: {}", detail);
    }
    if let Some(f) = embedding_finding(&config.local_model, &avail) {
        findings.push(f);
    }

    match completion_handle {
        None => {
            let cloud = crate::commands::ask::cloud_that_answers(config);
            report.completion_model_status = match cloud {
                Some(provider) => format!("{} (Cloud, not probed)", provider.display_name()),
                None => "Not configured"
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
                    .to_string(),
            };
            // A server that is configured but not used is not "not configured".
            if !crate::commands::ask::local_server_configured(config) {
                findings.push(DoctorFinding::info(
                    "completion-not-configured",
                    DoctorCategory::Optional,
                    if cloud.is_some() {
                        "No local completion model configured"
                    } else {
                        "Completion model not configured"
                    },
                ));
            }
            None
        }
        Some(handle) => {
            let (completion_probe, readiness) = match handle.join() {
                Ok(v) => v,
                Err(payload) => std::panic::resume_unwind(payload),
            };
            let readiness = if generation_endpoint.trim().is_empty()
                && !matches!(
                    readiness,
                    checks::llm::CompletionReadiness::Ready
                        | checks::llm::CompletionReadiness::Cold
                        | checks::llm::CompletionReadiness::Loading
                        | checks::llm::CompletionReadiness::Busy
                ) {
                checks::llm::CompletionReadiness::EmptyUrl
            } else {
                readiness
            };
            match completion_probe {
                ProbeResult::Healthy(model) => {
                    let label = if model.trim().is_empty() {
                        "ready".to_string()
                    } else {
                        model
                    };
                    report.completion_model_status = format!("{label} @ {shown_endpoint}");
                }
                ProbeResult::ReachableAfterRetry {
                    val: model,
                    retries,
                } => {
                    report.completion_model_status = format!(
                        "{} @ {} (reachable after retry: flaky/transient - {})",
                        model,
                        shown_endpoint,
                        format!(
                            "{} {}",
                            retries,
                            if retries == 1 { "retry" } else { "retries" }
                        )
                        .if_supports_color(Stream::Stdout, |s| s.green())
                    );
                }
                ProbeResult::Unreachable { err, retries } => {
                    let (code, status_prefix, _) =
                        checks::llm::completion_probe_failure_kind_for(readiness);
                    tracing::debug!("Full completion model error: {}", err);
                    let classified = matches!(
                        readiness,
                        checks::llm::CompletionReadiness::Cold
                            | checks::llm::CompletionReadiness::Loading
                            | checks::llm::CompletionReadiness::Busy
                    );
                    if classified {
                        report.completion_model_status = status_prefix.to_string();
                    } else {
                        let (truncated, retry_suffix, detail_hint) =
                            checks::llm::completion_status_detail(&err, retries);
                        report.completion_model_status =
                            format!("{status_prefix} ({truncated}{retry_suffix}){detail_hint}");
                    }
                    findings.push(DoctorFinding::warn(
                        code,
                        DoctorCategory::Optional,
                        checks::llm::classified_completion_finding_message(
                            readiness, &err, retries,
                        ),
                    ));
                }
            }
            readiness.as_json_str()
        }
    }
}

/// Persist `doctor-results.json` for the web dashboard health score and
/// change-context `doctor.topFindings` (0129).
///
/// Schema (0109 + 0129 additive):
/// ```json
/// {
///   "failures": N,
///   "timestamp": "RFC3339",
///   "readyForPublish": bool,
///   "block": u64,
///   "warn": u64,
///   "info": u64,
///   "findings": [
///     { "code", "severity", "message", "remediation"? }
///   ]
/// }
/// ```
///
/// **`failures`** = [`dashboard_failures`] — `count(block) + count(warn where
/// category != optional)`. Optional backends never contribute. Dashboard/health
/// readers still use only `failures` / counts; unknown `findings` is ignored.
///
/// **`findings`** (0129 + 0138): top-N **action-critical** findings for agent
/// packets — block always; warn when category != Optional; info never.
/// Eligibility is shared with [`dashboard_failures`] via [`is_action_critical`].
/// Optional-category warns are **excluded** (they remain on full `doctor --json`
/// `findings[]`, which includes `category`). Severity-first re-sort (block
/// before warn, then code, then message) before cap 5. Optional
/// `remediation` when present (never null).
/// **`sessionPriority` is omitted** (0225): config-relative; a persisted
/// `later` would lie after a gate/intent flip. CLI `doctor --json` includes it.
/// **`acknowledged` / `acknowledgedAt` are omitted** (0226): same sidecar freeze.
///
/// Legacy `results: [{passed}]` array shape is accepted on read only (writers
/// no longer emit it).
///
/// Returns `Err` on I/O failure; the caller logs a warning and continues.
fn write_doctor_results(layout: &Layout, findings: &[DoctorFinding]) -> Result<()> {
    let counts = summarize(findings);
    let failures = dashboard_failures(findings);
    let top = select_sidecar_top_findings(findings);
    let findings_json: Vec<serde_json::Value> = top
        .into_iter()
        .map(|f| {
            let mut obj = serde_json::Map::new();
            obj.insert("code".into(), json!(f.code));
            obj.insert("severity".into(), json!(f.severity.as_str()));
            obj.insert("message".into(), json!(f.message));
            if let Some(ref rem) = f.remediation {
                obj.insert("remediation".into(), json!(rem));
            }
            // 0225/0226: omit sessionPriority, acknowledged, acknowledgedAt.
            serde_json::Value::Object(obj)
        })
        .collect();
    let body = json!({
        "failures": failures,
        "timestamp": Utc::now().to_rfc3339(),
        "readyForPublish": ready_for_publish(findings),
        "block": counts.block,
        "warn": counts.warn,
        "info": counts.info,
        "findings": findings_json,
    });
    let path = layout.state_subdir().join("doctor-results.json");
    std::fs::write(
        path.as_std_path(),
        serde_json::to_vec_pretty(&body).into_diagnostic()?,
    )
    .into_diagnostic()?;
    Ok(())
}

/// Select top-N action-critical findings for the doctor sidecar (0129 + 0138).
///
/// Filter: [`is_action_critical`] — block always; warn when category != Optional;
/// info never. Optional-category warns are excluded (full `doctor --json` remains
/// complete). Sort: block before warn, then code, then message — **before** take(5).
/// Eligibility shared with [`dashboard_failures`]; list vs count remain separate.
fn select_sidecar_top_findings(findings: &[DoctorFinding]) -> Vec<&DoctorFinding> {
    let mut selected: Vec<&DoctorFinding> =
        findings.iter().filter(|f| is_action_critical(f)).collect();
    selected.sort_by(|a, b| {
        sidecar_severity_rank(a.severity)
            .cmp(&sidecar_severity_rank(b.severity))
            .then_with(|| a.code.cmp(&b.code))
            .then_with(|| a.message.cmp(&b.message))
    });
    selected.into_iter().take(5).collect()
}

fn sidecar_severity_rank(severity: DoctorSeverity) -> u8 {
    match severity {
        DoctorSeverity::Block => 0,
        DoctorSeverity::Warn => 1,
        DoctorSeverity::Info => 2,
    }
}

fn print_vram_section() {
    #[cfg(target_os = "windows")]
    {
        use crate::platform::gpu::{VramPressure, classify, query_vram_usage};
        match query_vram_usage() {
            Ok(info) => {
                let usage_gb = info.current_usage as f64 / 1_073_741_824.0;
                let budget_gb = info.budget_bytes as f64 / 1_073_741_824.0;
                let pressure = classify(&info);

                let is_arc = info.adapter_name.to_lowercase().contains("arc");
                let note = if is_arc && info.current_usage == 0 {
                    " (Driver limitation: zero-usage reporting on Intel Arc)"
                        .if_supports_color(Stream::Stdout, |s| s.yellow())
                        .to_string()
                } else {
                    "".to_string()
                };

                let usage_str = format!("{:.1}", usage_gb);
                let color_usage = match pressure {
                    VramPressure::Ok => usage_str
                        .if_supports_color(Stream::Stdout, |s| s.white())
                        .to_string(),
                    VramPressure::High => usage_str
                        .if_supports_color(Stream::Stdout, |s| {
                            s.style(Style::new().yellow().bold())
                        })
                        .to_string(),
                    VramPressure::Critical => usage_str
                        .if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold()))
                        .to_string(),
                };
                println!(
                    "{:<20} {} GB / {:.1} GB{}",
                    "GPU VRAM:".if_supports_color(Stream::Stdout, |s| s.bold()),
                    color_usage,
                    budget_gb,
                    note
                );
            }
            Err(e) => println!(
                "{:<20} unavailable ({})",
                "GPU VRAM:".if_supports_color(Stream::Stdout, |s| s.bold()),
                e.if_supports_color(Stream::Stdout, |s| s.yellow())
            ),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        println!("{:<20} n/a (Windows-only monitoring)", "GPU VRAM:");
    }
}

#[cfg(test)]
mod tests;
