use comfy_table::{Cell, Color, Table};
use miette::{IntoDiagnostic, Result};
use owo_colors::{OwoColorize, Stream, Style};
use serde::Serialize;

use crate::commands::helpers::{get_layout, load_ledger_config};
use crate::config::model::Config;
use crate::impact::budget::{
    AUDIT_BUDGET_WARN, AnalysisBudget, CompletenessFilter, CompletenessStop, HistoryWalkStop,
    apply_resolved_history_budget, completeness_for_error, completeness_for_overall,
    completeness_for_walk, eprint_walk_stop, install_cancel_flag, is_overall_stop,
    poll_overall_stop, resolve_audit_overall_budget_secs,
};
use crate::impact::hotspots::{HotspotQuery, calculate_hotspots_detailed};
use crate::impact::packet::Hotspot;
use crate::impact::temporal::GixHistoryProvider;
use crate::ledger::db::LedgerDb;
use crate::ledger::reason::{format_audit_reason_line, format_audit_risk_line};
use crate::ledger::transaction::TransactionManager;
use crate::ledger::types::LedgerEntry;
use crate::ledger::ui::{LedgerStatus, get_change_type_icon, get_status_icon, with_icon};
use crate::output::human::{format_audit_hotspot_line, format_churn_line};
use crate::output::table::{apply_table_style, resolve_table_style};
use crate::state::storage::StorageManager;
use crate::verify::results::{VERIFY_HISTORY, VerifyHistoryRecord};
use crate::verify::run_coverage::{RunCoverage, coverage_label};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAuditReport {
    pub velocity: VelocitySummary,
    pub churn: Vec<ChurnEntry>,
    pub unaudited_drift: Vec<DriftEntry>,
    pub hotspots: Vec<Hotspot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completeness: Option<crate::impact::budget::AnalysisCompleteness>,
    pub ci_trend: Vec<bool>,
    /// What each `ci_trend` run covered, same order; empty when none says.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ci_trend_coverage: Vec<Option<RunCoverage>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ci_trend_no_checks: Vec<CiTrendNoCheckItem>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ci_trend_no_checks_truncated: bool,
    /// True when `VERIFY_HISTORY` exists but JSON parse failed. Omitted when false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ci_trend_corrupt: bool,
    /// The last runs of any kind, oldest first, for the text report only.
    #[serde(skip)]
    ci_trend_render: Vec<CiTrendRenderOutcome>,
    pub recent_entries: Vec<AuditEntry>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CiTrendNoCheckItem {
    pub timestamp: String,
    pub duration_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<RunCoverage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CiTrendRenderOutcome {
    Passed(Option<RunCoverage>),
    Failed(Option<RunCoverage>),
    NoChecks(String, Option<RunCoverage>),
}

#[derive(Debug, Default)]
struct CiTrendProjection {
    ci_trend: Vec<bool>,
    ci_trend_coverage: Vec<Option<RunCoverage>>,
    ci_trend_no_checks: Vec<CiTrendNoCheckItem>,
    ci_trend_no_checks_truncated: bool,
    ci_trend_render: Vec<CiTrendRenderOutcome>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VelocitySummary {
    pub last_7_days: i64,
    pub last_30_days: i64,
    pub total: i64,
    pub pending: i64,
    pub federated: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChurnEntry {
    pub entity: String,
    pub count: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftEntry {
    pub file_path: String,
    pub change_type: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: i64,
    pub tx_id: String,
    pub entity: String,
    pub trace_id: Option<String>,
    pub origin: String,
    pub summary: String,
    pub reason: String,
    pub change_type: crate::ledger::ChangeType,
    pub committed_at: String,
    pub is_breaking: bool,
    pub signature: Option<String>,
    pub public_key: Option<String>,
    pub risk: Option<String>,
    pub related_tickets: Option<String>,
    pub provenance: Vec<ProvenanceEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_basis: Option<String>,
    #[serde(skip)]
    pub category: crate::ledger::types::Category,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceEntry {
    pub entity: String,
    pub symbol_name: String,
    pub symbol_type: String,
    pub action: crate::ledger::provenance::ProvenanceAction,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AuditRunOpts {
    /// Test injection. CLI leaves `None`; unscoped execute installs Ctrl-C once.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Test injection. CLI leaves `None`.
    pub overall_deadline_override: Option<Instant>,
}

pub fn execute_ledger_audit(
    entity: Option<String>,
    include_unaudited: bool,
    limit: usize,
    offset: usize,
    json: bool,
    timeout: Option<u64>,
) -> Result<()> {
    execute_ledger_audit_in(
        entity,
        include_unaudited,
        limit,
        offset,
        json,
        timeout,
        AuditRunOpts::default(),
        None,
    )
}

pub(crate) fn audit_overall_stop_line(stage: &str, stop: CompletenessStop) -> String {
    match stop {
        CompletenessStop::Cancelled => format!("Audit stopped: cancelled ({stage})."),
        CompletenessStop::Budget | CompletenessStop::Error => {
            format!("Audit stopped: overall budget ({stage}).")
        }
    }
}

fn eprint_audit_overall_stop(stop: CompletenessStop) {
    if stop == CompletenessStop::Budget {
        eprintln!("{AUDIT_BUDGET_WARN}");
    }
}

fn empty_velocity() -> VelocitySummary {
    VelocitySummary {
        last_7_days: 0,
        last_30_days: 0,
        total: 0,
        pending: 0,
        federated: 0,
    }
}

fn empty_project_audit_report(
    completeness: Option<crate::impact::budget::AnalysisCompleteness>,
) -> ProjectAuditReport {
    ProjectAuditReport {
        velocity: empty_velocity(),
        churn: vec![],
        unaudited_drift: vec![],
        hotspots: vec![],
        completeness,
        ci_trend: vec![],
        ci_trend_coverage: vec![],
        ci_trend_no_checks: vec![],
        ci_trend_no_checks_truncated: false,
        ci_trend_corrupt: false,
        ci_trend_render: vec![],
        recent_entries: vec![],
    }
}

fn overall_completeness(
    stop: CompletenessStop,
    overall_secs: u64,
    stage: &str,
) -> crate::impact::budget::AnalysisCompleteness {
    completeness_for_overall(stop, Some(overall_secs).filter(|s| *s > 0), stage)
}

fn keep_or_set_overall(
    existing: Option<crate::impact::budget::AnalysisCompleteness>,
    stop: CompletenessStop,
    overall_secs: u64,
    stage: &str,
) -> Option<crate::impact::budget::AnalysisCompleteness> {
    if existing.as_ref().is_some_and(is_overall_stop) {
        existing
    } else {
        Some(overall_completeness(stop, overall_secs, stage))
    }
}

fn unscoped_audit_hotspot_query(
    commits: usize,
    limit: usize,
    decay_half_life: usize,
    history_budget_secs: u64,
    overall_deadline: Option<Instant>,
    cancel: Arc<AtomicBool>,
) -> HotspotQuery {
    HotspotQuery {
        commits,
        limit,
        decay_half_life,
        budget: Some(AnalysisBudget::capped_by_overall(
            history_budget_secs,
            overall_deadline,
            cancel,
        )),
        skip_unindexed_complexity_fallback: overall_deadline.is_some(),
        ..Default::default()
    }
}

fn emit_project_audit_json(
    report: &ProjectAuditReport,
    json_out: Option<&mut Vec<u8>>,
) -> Result<()> {
    let encoded = serde_json::to_string_pretty(report).into_diagnostic()?;
    if let Some(buf) = json_out {
        buf.write_all(encoded.as_bytes())
            .map_err(|e| miette::miette!("Failed to write audit JSON: {e}"))?;
        buf.write_all(b"\n")
            .map_err(|e| miette::miette!("Failed to write audit JSON: {e}"))?;
    } else {
        println!("{encoded}");
    }
    Ok(())
}

fn emit_unscoped_report(
    report: &ProjectAuditReport,
    include_unaudited: bool,
    limit: usize,
    offset: usize,
    json: bool,
    json_out: Option<&mut Vec<u8>>,
) -> Result<()> {
    let overall = report.completeness.as_ref().is_some_and(is_overall_stop);
    let stop = report
        .completeness
        .as_ref()
        .map(|c| c.stop)
        .unwrap_or(CompletenessStop::Budget);
    if json {
        if overall {
            eprint_audit_overall_stop(stop);
        }
        emit_project_audit_json(report, json_out)?;
        return Ok(());
    }
    if overall {
        let stage = report
            .completeness
            .as_ref()
            .and_then(|c| c.stage.as_deref())
            .unwrap_or("storage");
        let line = audit_overall_stop_line(stage, stop);
        if let Some(buf) = json_out {
            buf.write_all(line.as_bytes())
                .map_err(|e| miette::miette!("Failed to write audit stop line: {e}"))?;
            buf.write_all(b"\n")
                .map_err(|e| miette::miette!("Failed to write audit stop line: {e}"))?;
        } else {
            println!("{line}");
        }
        if !report_has_human_body(report) {
            return Ok(());
        }
    }
    render_project_audit_human(report, include_unaudited, limit, offset);
    Ok(())
}

fn emit_skip_open_storage(
    stop: CompletenessStop,
    overall_secs: u64,
    json: bool,
    json_out: Option<&mut Vec<u8>>,
) -> Result<()> {
    let completeness = overall_completeness(stop, overall_secs, "storage");
    let stop = completeness.stop;
    let report = empty_project_audit_report(Some(completeness));
    if json {
        eprint_audit_overall_stop(stop);
        return emit_project_audit_json(&report, json_out);
    }
    let line = audit_overall_stop_line("storage", stop);
    if let Some(buf) = json_out {
        buf.write_all(line.as_bytes())
            .map_err(|e| miette::miette!("Failed to write audit stop line: {e}"))?;
        buf.write_all(b"\n")
            .map_err(|e| miette::miette!("Failed to write audit stop line: {e}"))?;
    } else {
        println!("{line}");
    }
    Ok(())
}

fn should_eprint_walk_stop(overall_deadline: Option<Instant>, cancel: &AtomicBool) -> bool {
    poll_overall_stop(overall_deadline, cancel).is_none()
}

#[allow(clippy::too_many_arguments)]
fn audit_completeness_after_walk(
    walk_stop: HistoryWalkStop,
    commits_requested: u64,
    commits_walked: u64,
    days_requested: Option<u64>,
    head: Option<String>,
    history_budget_secs: u64,
    overall_deadline: Option<Instant>,
    overall_secs: u64,
    cancel: &AtomicBool,
) -> Option<crate::impact::budget::AnalysisCompleteness> {
    let walk_complete = matches!(walk_stop, HistoryWalkStop::Complete);
    if !walk_complete && let Some(stop) = poll_overall_stop(overall_deadline, cancel) {
        return Some(overall_completeness(stop, overall_secs, "hotspots"));
    }
    completeness_for_walk(
        walk_stop,
        commits_requested,
        commits_walked,
        days_requested,
        CompletenessFilter::Unfiltered,
        head,
        Some(history_budget_secs).filter(|s| *s > 0),
    )
}

fn report_has_human_body(report: &ProjectAuditReport) -> bool {
    report.velocity.last_7_days != 0
        || report.velocity.last_30_days != 0
        || report.velocity.total != 0
        || report.velocity.pending != 0
        || report.velocity.federated != 0
        || !report.churn.is_empty()
        || !report.unaudited_drift.is_empty()
        || !report.hotspots.is_empty()
        || !report.ci_trend.is_empty()
        || !report.ci_trend_no_checks.is_empty()
        || !report.ci_trend_render.is_empty()
        || report.ci_trend_corrupt
        || !report.recent_entries.is_empty()
}

fn print_unscoped_title() {
    println!(
        "{}",
        "Ledgerful Project Audit"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().underline()))
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_ledger_audit_in(
    entity: Option<String>,
    include_unaudited: bool,
    limit: usize,
    offset: usize,
    json: bool,
    timeout: Option<u64>,
    opts: AuditRunOpts,
    json_out: Option<&mut Vec<u8>>,
) -> Result<()> {
    let layout = get_layout()?;

    if let Some(path) = entity {
        let mut storage = StorageManager::open_read_only_sqlite_only(&layout)?;
        if !json {
            print_unscoped_title();
        }
        let config = load_ledger_config(&layout)?;
        let manager = TransactionManager::new(&mut storage, layout.root.clone().into(), config);
        let normalized =
            crate::util::path::normalize_relative_path(layout.root.as_std_path(), &path)
                .unwrap_or_else(|_| path.clone());

        let is_file = looks_like_file_path(&path);

        audit_entity(
            &manager,
            &path,
            if is_file { Some(&normalized) } else { None },
            limit,
            offset,
            json,
        )?;
        return Ok(());
    }

    let mut config = load_ledger_config(&layout)?;
    apply_resolved_history_budget(&mut config, None);
    let overall_secs = resolve_audit_overall_budget_secs(timeout, config.audit.overall_budget_secs);
    let cancel = opts.cancel.clone().unwrap_or_else(install_cancel_flag);
    let overall_deadline = opts
        .overall_deadline_override
        .or_else(|| (overall_secs > 0).then(|| Instant::now() + Duration::from_secs(overall_secs)));

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        return emit_skip_open_storage(stop, overall_secs, json, json_out);
    }

    let storage = StorageManager::open_read_only_sqlite_only(&layout)?;
    if !json {
        print_unscoped_title();
    }
    let report = gather_audit_data(
        &storage,
        include_unaudited,
        limit,
        offset,
        config,
        Arc::clone(&cancel),
        overall_deadline,
        overall_secs,
    )?;
    emit_unscoped_report(&report, include_unaudited, limit, offset, json, json_out)
}

fn looks_like_file_path(s: &str) -> bool {
    // Contains a path separator (forward or backslash)
    if s.contains('/') || s.contains('\\') {
        return true;
    }
    // Has a file extension: a '.' followed by 1-8 alphanumeric chars at the end
    if let Some(dot_pos) = s.rfind('.') {
        let after_dot = &s[dot_pos + 1..];
        if !after_dot.is_empty()
            && after_dot.len() <= 8
            && after_dot.chars().all(|c| c.is_alphanumeric())
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn gather_audit_data(
    storage: &StorageManager,
    include_unaudited: bool,
    limit: usize,
    offset: usize,
    config: Config,
    cancel: Arc<AtomicBool>,
    overall_deadline: Option<Instant>,
    overall_secs: u64,
) -> Result<ProjectAuditReport> {
    let layout = get_layout()?;
    let db = LedgerDb::new(storage.get_connection());

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        return Ok(empty_project_audit_report(Some(overall_completeness(
            stop,
            overall_secs,
            "velocity",
        ))));
    }

    // Opening a second connection for the manager avoids borrow conflicts
    let mut storage_mut = StorageManager::open_read_only_sqlite_only(&layout)?;
    let manager =
        TransactionManager::new(&mut storage_mut, layout.root.clone().into(), config.clone());

    let v_7 = db
        .get_transaction_velocity(7)
        .map_err(|e| miette::miette!("{}", e))?;
    let v_30 = db
        .get_transaction_velocity(30)
        .map_err(|e| miette::miette!("{}", e))?;
    let total = db
        .get_transaction_velocity(36500)
        .map_err(|e| miette::miette!("{}", e))?;
    let pending_count = manager
        .get_all_pending()
        .map_err(|e| miette::miette!("{}", e))?
        .len() as i64;

    let mut velocity = VelocitySummary {
        last_7_days: v_7 as i64,
        last_30_days: v_30 as i64,
        total: total as i64,
        pending: pending_count,
        federated: 0,
    };

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        return Ok(ProjectAuditReport {
            velocity,
            churn: vec![],
            unaudited_drift: vec![],
            hotspots: vec![],
            completeness: Some(overall_completeness(stop, overall_secs, "federated")),
            ci_trend: vec![],
            ci_trend_coverage: vec![],
            ci_trend_no_checks: vec![],
            ci_trend_no_checks_truncated: false,
            ci_trend_corrupt: false,
            ci_trend_render: vec![],
            recent_entries: vec![],
        });
    }

    // Named 0243 swallow: DB error → federated: 0. Leave-gated so an overall
    // stop cannot depend on this fail-open (0327 dummy equality count).
    let federated_count = db
        .get_federated_entries_by_entity("%", "%", 1000000)
        .map(|entries| entries.len() as i64)
        .unwrap_or(0);
    velocity.federated = federated_count;

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        return Ok(ProjectAuditReport {
            velocity,
            churn: vec![],
            unaudited_drift: vec![],
            hotspots: vec![],
            completeness: Some(overall_completeness(stop, overall_secs, "churn")),
            ci_trend: vec![],
            ci_trend_coverage: vec![],
            ci_trend_no_checks: vec![],
            ci_trend_no_checks_truncated: false,
            ci_trend_corrupt: false,
            ci_trend_render: vec![],
            recent_entries: vec![],
        });
    }

    let churn_data = db
        .get_top_churned_entities(limit)
        .map_err(|e| miette::miette!("{}", e))?;
    let churn = churn_data
        .into_iter()
        .map(|(e, c)| ChurnEntry {
            entity: e,
            count: c as i64,
        })
        .collect();

    let unaudited_drift = if include_unaudited {
        let unaudited = manager
            .get_all_unaudited()
            .map_err(|e| miette::miette!("{}", e))?;
        unaudited
            .into_iter()
            .map(|u| DriftEntry {
                file_path: u.entity,
                change_type: format!("{:?}", u.category),
            })
            .collect()
    } else {
        vec![]
    };

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        return Ok(ProjectAuditReport {
            velocity,
            churn,
            unaudited_drift,
            hotspots: vec![],
            completeness: Some(overall_completeness(stop, overall_secs, "hotspots")),
            ci_trend: vec![],
            ci_trend_coverage: vec![],
            ci_trend_no_checks: vec![],
            ci_trend_no_checks_truncated: false,
            ci_trend_corrupt: false,
            ci_trend_render: vec![],
            recent_entries: vec![],
        });
    }

    let discovered = gix::discover(&layout.root).into_diagnostic()?;
    let history_provider = GixHistoryProvider::new(&discovered);
    let commits = config.hotspots.max_commits;
    let query = unscoped_audit_hotspot_query(
        commits,
        limit,
        config.hotspots.decay_half_life,
        config.hotspots.history_budget_secs,
        overall_deadline,
        Arc::clone(&cancel),
    );
    let mut walk_complete = false;
    let (hotspots, mut completeness) =
        match calculate_hotspots_detailed(storage, &history_provider, &query) {
            Ok(calc) => {
                walk_complete = matches!(calc.walk_stop, HistoryWalkStop::Complete);
                if should_eprint_walk_stop(overall_deadline, &cancel) {
                    eprint_walk_stop(calc.walk_stop, calc.commits_walked, commits);
                }
                let completeness = audit_completeness_after_walk(
                    calc.walk_stop,
                    commits as u64,
                    calc.commits_walked as u64,
                    query.days,
                    calc.head,
                    config.hotspots.history_budget_secs,
                    overall_deadline,
                    overall_secs,
                    &cancel,
                );
                (calc.hotspots, completeness)
            }
            Err(e) => {
                tracing::warn!(error = %e, "audit hotspots history failed");
                eprintln!("warning: audit hotspots unavailable: {e}");
                let completeness = if let Some(stop) = poll_overall_stop(overall_deadline, &cancel)
                {
                    Some(overall_completeness(stop, overall_secs, "hotspots"))
                } else {
                    Some(completeness_for_error(
                        commits as u64,
                        query.days,
                        CompletenessFilter::Unfiltered,
                        Some(config.hotspots.history_budget_secs).filter(|s| *s > 0),
                    ))
                };
                (Vec::new(), completeness)
            }
        };

    if !walk_complete && let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        completeness = keep_or_set_overall(completeness, stop, overall_secs, "hotspots");
        return Ok(ProjectAuditReport {
            velocity,
            churn,
            unaudited_drift,
            hotspots,
            completeness,
            ci_trend: vec![],
            ci_trend_coverage: vec![],
            ci_trend_no_checks: vec![],
            ci_trend_no_checks_truncated: false,
            ci_trend_corrupt: false,
            ci_trend_render: vec![],
            recent_entries: vec![],
        });
    }

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        completeness = keep_or_set_overall(completeness, stop, overall_secs, "ci_trend");
        return Ok(ProjectAuditReport {
            velocity,
            churn,
            unaudited_drift,
            hotspots,
            completeness,
            ci_trend: vec![],
            ci_trend_coverage: vec![],
            ci_trend_no_checks: vec![],
            ci_trend_no_checks_truncated: false,
            ci_trend_corrupt: false,
            ci_trend_render: vec![],
            recent_entries: vec![],
        });
    }

    let history_path = layout.reports_dir().join(VERIFY_HISTORY);
    let mut ci_trend_corrupt = false;
    let CiTrendProjection {
        ci_trend,
        ci_trend_coverage,
        ci_trend_no_checks,
        ci_trend_no_checks_truncated,
        ci_trend_render,
    } = if history_path.exists() {
        let content = std::fs::read_to_string(&history_path).into_diagnostic()?;
        match crate::verify::results::parse_verify_history(&content) {
            Ok(history) => project_ci_history(history, limit),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    path = %history_path,
                    "failed to parse verify history JSON"
                );
                ci_trend_corrupt = true;
                CiTrendProjection::default()
            }
        }
    } else {
        CiTrendProjection::default()
    };

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        completeness = keep_or_set_overall(completeness, stop, overall_secs, "recent");
        return Ok(ProjectAuditReport {
            velocity,
            churn,
            unaudited_drift,
            hotspots,
            completeness,
            ci_trend,
            ci_trend_coverage,
            ci_trend_no_checks,
            ci_trend_no_checks_truncated,
            ci_trend_corrupt,
            ci_trend_render,
            recent_entries: vec![],
        });
    }

    let recent = db
        .get_recent_ledger_entries_paginated(limit, offset)
        .map_err(|e| miette::miette!("{}", e))?;

    let recent_entries = audit_entries_from_ledger_entries(&db, recent)?;

    if let Some(stop) = poll_overall_stop(overall_deadline, &cancel) {
        completeness = keep_or_set_overall(completeness, stop, overall_secs, "recent");
    }

    Ok(ProjectAuditReport {
        velocity,
        churn,
        unaudited_drift,
        hotspots,
        completeness,
        ci_trend,
        ci_trend_coverage,
        ci_trend_no_checks,
        ci_trend_no_checks_truncated,
        ci_trend_corrupt,
        ci_trend_render,
        recent_entries,
    })
}

fn project_ci_history(history: Vec<VerifyHistoryRecord>, limit: usize) -> CiTrendProjection {
    let mut projection = CiTrendProjection::default();
    for record in history.into_iter().rev() {
        let VerifyHistoryRecord {
            timestamp,
            passed,
            duration_secs,
            tx_id,
            head,
            no_checks: stored_reason,
            coverage,
        } = record;
        let outcome = if passed && let Some(stored_reason) = stored_reason {
            let reason = crate::verify::no_checks::reason_label(&stored_reason).to_string();
            if projection.ci_trend_no_checks.len() < limit {
                projection.ci_trend_no_checks.push(CiTrendNoCheckItem {
                    timestamp,
                    duration_secs,
                    tx_id,
                    head,
                    reason: reason.clone(),
                    coverage: coverage.clone(),
                });
            } else {
                projection.ci_trend_no_checks_truncated = true;
            }
            CiTrendRenderOutcome::NoChecks(reason, coverage)
        } else {
            if projection.ci_trend.len() < limit {
                projection.ci_trend.push(passed);
                projection.ci_trend_coverage.push(coverage.clone());
            }
            if passed {
                CiTrendRenderOutcome::Passed(coverage)
            } else {
                CiTrendRenderOutcome::Failed(coverage)
            }
        };
        // The text report shows the last `limit` runs of any kind.
        if projection.ci_trend_render.len() < limit {
            projection.ci_trend_render.push(outcome);
        }
    }
    projection.ci_trend_render.reverse();
    if projection.ci_trend_coverage.iter().all(Option::is_none) {
        projection.ci_trend_coverage.clear();
    }
    projection
}

fn audit_entry_from_ledger(
    entry: LedgerEntry,
    provenance: Vec<ProvenanceEntry>,
    match_basis: Option<&str>,
) -> AuditEntry {
    let reason_kind =
        crate::ledger::reason::classify_reason_kind(&entry.reason).map(|s| s.to_string());
    let risk_source =
        crate::ledger::reason::classify_risk_source(entry.risk.as_deref(), entry.category)
            .map(|s| s.to_string());
    AuditEntry {
        id: entry.id,
        tx_id: entry.tx_id,
        entity: entry.entity,
        trace_id: entry.trace_id,
        origin: entry.origin,
        summary: entry.summary,
        reason: entry.reason,
        change_type: entry.change_type,
        committed_at: entry.committed_at,
        is_breaking: entry.is_breaking,
        signature: entry.signature,
        public_key: entry.public_key,
        risk: entry.risk,
        related_tickets: entry.related_tickets,
        provenance,
        reason_kind,
        risk_source,
        match_basis: match_basis.map(|s| s.to_string()),
        category: entry.category,
    }
}

fn audit_entries_from_ledger_entries(
    db: &LedgerDb<'_>,
    entries: Vec<LedgerEntry>,
) -> Result<Vec<AuditEntry>> {
    let mut audit_entries = Vec::new();
    for entry in entries {
        let provenance_data = db
            .get_token_provenance_for_tx(&entry.tx_id)
            .map_err(|e| miette::miette!("{}", e))?;

        let provenance = provenance_data
            .into_iter()
            .map(|p| ProvenanceEntry {
                entity: p.entity,
                symbol_name: p.symbol_name,
                symbol_type: p.symbol_type,
                action: p.action,
            })
            .collect();

        audit_entries.push(audit_entry_from_ledger(entry, provenance, None));
    }

    Ok(audit_entries)
}

fn ci_trend_human_placeholder(ci_trend_corrupt: bool) -> &'static str {
    if ci_trend_corrupt {
        "CI trend unreadable (ciTrendCorrupt)."
    } else {
        "No history yet."
    }
}

fn push_ci_trend_outcome(trend_str: &mut String, outcome: &CiTrendRenderOutcome) {
    let coverage = match outcome {
        CiTrendRenderOutcome::Passed(coverage) => {
            trend_str.push_str(
                &"PASS"
                    .if_supports_color(Stream::Stdout, |s| s.green())
                    .to_string(),
            );
            coverage
        }
        CiTrendRenderOutcome::Failed(coverage) => {
            trend_str.push_str(
                &"FAIL"
                    .if_supports_color(Stream::Stdout, |s| s.red())
                    .to_string(),
            );
            coverage
        }
        CiTrendRenderOutcome::NoChecks(reason, coverage) => {
            let text = format!("NO CHECKS ({reason})");
            trend_str.push_str(
                &text
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
                    .to_string(),
            );
            coverage
        }
    };
    trend_str.push_str(&format!(" ({}) ", coverage_label(coverage.as_ref())));
}

fn ci_trend_human_line(report: &ProjectAuditReport) -> String {
    if report.ci_trend_corrupt || report.ci_trend_render.is_empty() {
        return ci_trend_human_placeholder(report.ci_trend_corrupt).to_string();
    }
    let mut trend_str = String::new();
    for outcome in &report.ci_trend_render {
        push_ci_trend_outcome(&mut trend_str, outcome);
    }
    trend_str
}

/// What stands under a heading without entries. `--limit 0` hides them, so it
/// says nothing about whether there are any (0834).
fn nothing_listed(limit: usize) -> &'static str {
    if limit == 0 {
        "Not shown (limit 0)."
    } else {
        "None."
    }
}

fn render_project_audit_human(
    report: &ProjectAuditReport,
    include_unaudited: bool,
    limit: usize,
    _offset: usize,
) {
    println!(
        "\n{}",
        "PROJECT VELOCITY"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().blue().bold()))
    );
    println!(
        "  Last 7 Days:   {}",
        report
            .velocity
            .last_7_days
            .to_string()
            .if_supports_color(Stream::Stdout, |s| s.yellow())
    );
    println!(
        "  Last 30 Days:  {}",
        report
            .velocity
            .last_30_days
            .to_string()
            .if_supports_color(Stream::Stdout, |s| s.yellow())
    );
    println!(
        "  Total Commits: {}",
        report
            .velocity
            .total
            .to_string()
            .if_supports_color(Stream::Stdout, |s| s.cyan())
    );
    println!(
        "  Pending:       {}",
        report
            .velocity
            .pending
            .to_string()
            .if_supports_color(Stream::Stdout, |s| s.magenta())
    );
    println!(
        "  Federated:     {}",
        report
            .velocity
            .federated
            .to_string()
            .if_supports_color(Stream::Stdout, |s| s.magenta())
    );

    println!(
        "\n{}",
        format!("TOP CHURNED FILES (Limit: {})", limit)
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().blue().bold()))
    );
    if report.churn.is_empty() {
        println!("  {}", nothing_listed(limit));
    } else {
        for c in &report.churn {
            println!(
                "{}",
                format_churn_line(&c.entity, c.count)
                    .if_supports_color(Stream::Stdout, |s| s.cyan())
            );
        }
    }

    if include_unaudited {
        println!(
            "\n{}",
            "UNAUDITED DRIFT"
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold()))
        );
        if report.unaudited_drift.is_empty() {
            println!("  None.");
        } else {
            for d in &report.unaudited_drift {
                println!(
                    "  {:<40} {}",
                    d.file_path.if_supports_color(Stream::Stdout, |s| s.cyan()),
                    d.change_type
                        .if_supports_color(Stream::Stdout, |s| s.yellow())
                );
            }
        }
    }

    println!(
        "\n{}",
        format!("TOP HOTSPOTS (Limit: {})", limit)
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
    );
    if report.hotspots.is_empty() {
        println!("  {}", nothing_listed(limit));
    } else {
        for h in &report.hotspots {
            println!("{}", format_audit_hotspot_line(&h.path, h.display_score));
        }
    }

    println!(
        "\n{}",
        format!("CI TREND (Last {})", limit)
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
    );
    if limit == 0 && !report.ci_trend_corrupt {
        println!("  {}", nothing_listed(limit));
    } else {
        println!("  {}", ci_trend_human_line(report));
    }

    println!(
        "\n{}",
        "RECENT COMMITTED ENTRIES"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
    );
    if report.recent_entries.is_empty() {
        println!("  {}", nothing_listed(limit));
    } else {
        let mut table = Table::new();
        apply_table_style(&mut table, resolve_table_style());
        table.set_header(vec![
            Cell::new("ID").fg(Color::Cyan),
            Cell::new("TX ID").fg(Color::Cyan),
            Cell::new("Entity").fg(Color::Cyan),
            Cell::new("Change").fg(Color::Cyan),
            Cell::new("Summary").fg(Color::Cyan),
            Cell::new("Committed").fg(Color::Cyan),
        ]);

        for entry in &report.recent_entries {
            let entity_display = if entry.provenance.is_empty() {
                entry.entity.clone()
            } else {
                entry.provenance[0].entity.clone()
            };

            table.add_row(vec![
                Cell::new(entry.id.to_string()),
                Cell::new(&entry.tx_id[..8]).fg(Color::Yellow),
                Cell::new(&entity_display).fg(Color::Cyan),
                Cell::new(with_icon(
                    &get_change_type_icon(&entry.change_type),
                    format!("{:?}", entry.change_type),
                )),
                Cell::new(&entry.summary),
                Cell::new(&entry.committed_at),
            ]);
        }
        println!("{table}");
    }
}

fn audit_entity(
    manager: &TransactionManager,
    entity: &str,
    resolved_file: Option<&str>,
    limit: usize,
    offset: usize,
    json: bool,
) -> Result<()> {
    let db = LedgerDb::new(manager.get_connection());
    let payload = audit_entity_payload(manager, &db, entity, resolved_file, limit, offset)?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).into_diagnostic()?
        );
        return Ok(());
    }

    println!(
        "\nAudit History for {}:",
        entity.if_supports_color(Stream::Stdout, |s| s.cyan())
    );

    if limit == 0 {
        println!("  {}", nothing_listed(limit));
    } else if payload.exact.is_empty() {
        println!("  No exact committed entries found.");
    } else {
        print_audit_entry_list_from_audit(&payload.exact)?;
    }

    if !payload.related.is_empty() {
        println!(
            "\n{}",
            "--- Related Entries (Adjacent Modules/Directory) ---"
                .if_supports_color(Stream::Stdout, |s| s.dimmed())
        );
        print_audit_entry_list_from_audit(&payload.related)?;
    }

    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AuditEntityPayload {
    exact: Vec<AuditEntry>,
    related: Vec<AuditEntry>,
}

fn provenance_for_tx(db: &LedgerDb<'_>, tx_id: &str) -> Result<Vec<ProvenanceEntry>> {
    let provenance_data = db
        .get_token_provenance_for_tx(tx_id)
        .map_err(|e| miette::miette!("{}", e))?;
    Ok(provenance_data
        .into_iter()
        .map(|p| ProvenanceEntry {
            entity: p.entity,
            symbol_name: p.symbol_name,
            symbol_type: p.symbol_type,
            action: p.action,
        })
        .collect())
}

pub(crate) fn audit_entity_payload(
    manager: &TransactionManager,
    db: &LedgerDb<'_>,
    entity: &str,
    resolved_file: Option<&str>,
    limit: usize,
    offset: usize,
) -> Result<AuditEntityPayload> {
    let mut hits: Vec<(LedgerEntry, Option<&'static str>)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    let entity_entries = manager
        .get_ledger_entries_paginated(entity, 10_000, 0)
        .map_err(|e| miette::miette!("{}", e))?;
    let entity_basis = if resolved_file.is_some() {
        Some("entity")
    } else {
        None
    };
    for entry in entity_entries {
        if seen.insert(entry.tx_id.clone()) {
            hits.push((entry, entity_basis));
        }
    }

    if let Some(file_path) = resolved_file {
        let file_entries = db
            .find_transactions_by_file(file_path)
            .map_err(|e| miette::miette!("{}", e))?;
        for fe in file_entries {
            if fe.entity_normalized.replace('\\', "/") == file_path.replace('\\', "/")
                && seen.insert(fe.tx_id.clone())
            {
                hits.push((fe, Some("entity")));
            }
        }

        let changed = db
            .find_ledger_entries_by_changed_file(file_path)
            .map_err(|e| miette::miette!("{}", e))?;
        for fe in changed {
            if seen.insert(fe.tx_id.clone()) {
                hits.push((fe, Some("changed_files")));
            }
        }
    }

    hits.sort_by(|a, b| {
        b.0.committed_at
            .cmp(&a.0.committed_at)
            .then_with(|| b.0.tx_id.cmp(&a.0.tx_id))
    });
    let exact_ids: std::collections::HashSet<String> =
        hits.iter().map(|(e, _)| e.tx_id.clone()).collect();
    let exact_hits: Vec<(LedgerEntry, Option<&'static str>)> =
        hits.into_iter().skip(offset).take(limit).collect();

    let related_entries = if let Some(file_path) = resolved_file {
        let dir = std::path::Path::new(file_path)
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or("");

        if !dir.is_empty() {
            let mut related = db
                .get_related_ledger_entries(dir, limit)
                .map_err(|e| miette::miette!("{}", e))?;
            related.retain(|e| !exact_ids.contains(&e.tx_id));
            related
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let mut exact = Vec::new();
    for (entry, basis) in exact_hits {
        let provenance = provenance_for_tx(db, &entry.tx_id)?;
        exact.push(audit_entry_from_ledger(entry, provenance, basis));
    }
    let mut related = Vec::new();
    for entry in related_entries {
        let provenance = provenance_for_tx(db, &entry.tx_id)?;
        let basis = resolved_file.map(|_| "directory");
        related.push(audit_entry_from_ledger(entry, provenance, basis));
    }

    Ok(AuditEntityPayload { exact, related })
}

fn print_audit_entry_list_from_audit(entries: &[AuditEntry]) -> Result<()> {
    for entry in entries {
        let prefix = if entry.origin == "LOCAL" {
            format!(
                "{} [{:04}]",
                get_status_icon(LedgerStatus::Committed),
                entry.id
            )
            .if_supports_color(Stream::Stdout, |s| s.yellow())
            .to_string()
        } else {
            format!(
                "{} [FEDERATED: {}]",
                get_status_icon(LedgerStatus::Federated),
                entry.trace_id.as_deref().unwrap_or("UNKNOWN")
            )
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().magenta().bold()))
            .to_string()
        };

        println!(
            "\n{} committed on {}",
            prefix,
            entry
                .committed_at
                .if_supports_color(Stream::Stdout, |s| s.dimmed())
        );
        println!(
            "  Entity:  {}",
            entry.entity.if_supports_color(Stream::Stdout, |s| s.cyan())
        );
        println!(
            "  Summary: {}",
            entry
                .summary
                .if_supports_color(Stream::Stdout, |s| s.bold())
        );
        println!(
            "  Change:  {}",
            with_icon(
                &get_change_type_icon(&entry.change_type),
                format!("{:?}", entry.change_type),
            )
        );
        println!("  Reason:  {}", format_audit_reason_line(&entry.reason));
        if let Some(risk) = &entry.risk {
            println!(
                "  Risk:    {}",
                format_audit_risk_line(risk, entry.category)
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
            );
        }
        if let Some(sig) = &entry.signature {
            let display_sig = if sig.len() > 16 {
                &sig[..sig.floor_char_boundary(16)]
            } else {
                sig
            };
            println!(
                "  Sig:     {}...",
                display_sig
                    .to_string()
                    .if_supports_color(Stream::Stdout, |s| s.dimmed())
            );
        }
        if !entry.provenance.is_empty() {
            println!("  Symbols:");
            for p in &entry.provenance {
                let action_str = p.action.to_string();
                let formatted = match p.action {
                    crate::ledger::provenance::ProvenanceAction::Added => action_str
                        .if_supports_color(Stream::Stdout, |s| s.green())
                        .to_string(),
                    crate::ledger::provenance::ProvenanceAction::Modified => action_str
                        .if_supports_color(Stream::Stdout, |s| s.blue())
                        .to_string(),
                    crate::ledger::provenance::ProvenanceAction::Deleted => action_str
                        .if_supports_color(Stream::Stdout, |s| s.red())
                        .to_string(),
                };
                println!(
                    "    {} {:<10} {} ({})",
                    "•".if_supports_color(Stream::Stdout, |s| s.dimmed()),
                    formatted,
                    p.symbol_name,
                    p.symbol_type
                        .if_supports_color(Stream::Stdout, |s| s.dimmed())
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::keep_or_set_overall;
    use super::*;
    use crate::impact::budget::{
        AUDIT_BUDGET_WARN, CompletenessFilter, CompletenessStop, HistoryWalkStop,
        completeness_for_overall, completeness_for_walk, is_overall_stop, overall_deadline_fired,
        resolve_audit_overall_budget_secs,
    };
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn empty_audit_report(ci_trend_corrupt: bool) -> ProjectAuditReport {
        ProjectAuditReport {
            velocity: VelocitySummary {
                last_7_days: 0,
                last_30_days: 0,
                total: 0,
                pending: 0,
                federated: 0,
            },
            churn: vec![],
            unaudited_drift: vec![],
            hotspots: vec![],
            completeness: None,
            ci_trend: vec![],
            ci_trend_coverage: vec![],
            ci_trend_no_checks: vec![],
            ci_trend_no_checks_truncated: false,
            ci_trend_corrupt,
            ci_trend_render: vec![],
            recent_entries: vec![],
        }
    }

    #[test]
    fn verify_history_corrupt_human_does_not_say_no_history_yet() {
        let corrupt = ci_trend_human_placeholder(true);
        assert!(
            corrupt.contains("ciTrendCorrupt"),
            "corrupt placeholder must be greppable: {corrupt}"
        );
        assert!(
            !corrupt.contains("No history yet."),
            "file exists but unreadable must not look like missing history"
        );
        assert_eq!(ci_trend_human_placeholder(false), "No history yet.");
    }

    #[test]
    fn verify_history_ci_trend_corrupt_false_is_quiet_in_json() {
        let json = serde_json::to_value(empty_audit_report(false)).unwrap();
        assert!(
            json.get("ciTrendCorrupt").is_none(),
            "false must skip_serializing_if: {json}"
        );
    }

    #[test]
    fn verify_history_ci_trend_corrupt_true_is_serialized() {
        let json = serde_json::to_value(empty_audit_report(true)).unwrap();
        assert_eq!(json["ciTrendCorrupt"], true);
    }

    fn project_rows(rows: &[serde_json::Value], limit: usize) -> CiTrendProjection {
        let text = serde_json::to_string(rows).expect("history json");
        let history = crate::verify::results::parse_verify_history(&text).expect("history");
        project_ci_history(history, limit)
    }

    fn report_from_projection(projection: CiTrendProjection) -> ProjectAuditReport {
        let mut report = empty_audit_report(false);
        report.ci_trend = projection.ci_trend;
        report.ci_trend_coverage = projection.ci_trend_coverage;
        report.ci_trend_no_checks = projection.ci_trend_no_checks;
        report.ci_trend_no_checks_truncated = projection.ci_trend_no_checks_truncated;
        report.ci_trend_render = projection.ci_trend_render;
        report
    }

    #[test]
    fn audit_ci_trend_unmarked_history_json_is_byte_identical() {
        let projection = project_rows(
            &[
                json!({"timestamp":"2026-01-01T00:00:00Z","passed":false,"duration_secs":1,"tx_id":"old"}),
                json!({"timestamp":"2026-01-02T00:00:00Z","passed":true,"duration_secs":2,"tx_id":"new"}),
            ],
            10,
        );
        let report = report_from_projection(projection);
        let serialized = serde_json::to_string(&report).expect("json");
        assert_eq!(
            serialized,
            r#"{"velocity":{"last7Days":0,"last30Days":0,"total":0,"pending":0,"federated":0},"churn":[],"unauditedDrift":[],"hotspots":[],"ciTrend":[true,false],"recentEntries":[]}"#
        );
    }

    #[test]
    fn audit_ci_trend_mixed_rows_at_limit_keep_human_time_order() {
        let projection = project_rows(
            &[
                json!({"timestamp":"2026-09-01T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"real-0"}),
                json!({"timestamp":"2026-09-02T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-1","no_checks":"documents-only"}),
                json!({"timestamp":"2026-09-03T00:00:00Z","passed":false,"duration_secs":1,"tx_id":"real-2"}),
                json!({"timestamp":"2026-09-04T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-3","no_checks":"no-examined-changes"}),
                json!({"timestamp":"2026-09-05T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"real-4"}),
                json!({"timestamp":"2026-09-06T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-5","no_checks":"ignored-paths-only"}),
                json!({"timestamp":"2026-09-07T00:00:00Z","passed":false,"duration_secs":1,"tx_id":"fail-marked","no_checks":"documents-only"}),
            ],
            2,
        );
        let report = report_from_projection(projection);
        assert_eq!(report.ci_trend, vec![false, true]);
        assert_eq!(report.ci_trend_no_checks.len(), 2);
        assert_eq!(
            report.ci_trend_no_checks[0].timestamp,
            "2026-09-06T00:00:00Z"
        );
        assert_eq!(report.ci_trend_no_checks[0].reason, "ignored-paths-only");
        assert_eq!(
            report.ci_trend_no_checks[1].timestamp,
            "2026-09-04T00:00:00Z"
        );
        assert_eq!(report.ci_trend_no_checks[1].reason, "no-examined-changes");
        assert!(report.ci_trend_no_checks_truncated);
        let human = ci_trend_human_line(&report);
        assert_eq!(human.matches("NO CHECKS").count(), 1, "{human}");
        assert_eq!(human.matches("FAIL").count(), 1, "{human}");
        assert!(
            !human.contains("PASS"),
            "the text trend holds the last two runs of any kind: {human}"
        );
        let no_checks = human.find("NO CHECKS (ignored-paths-only)").expect(&human);
        let fail = human.find("FAIL").expect(&human);
        assert!(no_checks < fail, "oldest first: {human}");
        let value = serde_json::to_value(&report).expect("json");
        assert_eq!(value["ciTrend"], json!([false, true]));
        assert_eq!(value["ciTrendNoChecks"][0]["reason"], "ignored-paths-only");
        assert_eq!(
            value["ciTrendNoChecks"][0]["timestamp"],
            "2026-09-06T00:00:00Z"
        );
        assert_eq!(value["ciTrendNoChecks"][0]["txId"], "nc-5");
        assert_eq!(value["ciTrendNoChecks"][0]["durationSecs"], 0);
        assert!(value["ciTrendNoChecks"][0].get("head").is_none());
        assert_eq!(value["ciTrendNoChecks"][1]["reason"], "no-examined-changes");
        assert_eq!(value["ciTrendNoChecksTruncated"], true);
    }

    #[test]
    fn audit_ci_trend_coverage_stays_aligned_across_runs_without_checks() {
        let fast = json!({"scope":"fast","baseRef":"main","baseCommit":"1a2b3c4d"});
        let report = report_from_projection(project_rows(
            &[
                json!({"timestamp":"2026-09-01T00:00:00Z","passed":true,"duration_secs":1,"coverage":{"scope":"command"}}),
                json!({"timestamp":"2026-09-02T00:00:00Z","passed":true,"duration_secs":1,"coverage":{"scope":"full"}}),
                json!({"timestamp":"2026-09-03T00:00:00Z","passed":true,"duration_secs":0,"no_checks":"documents-only","coverage":{"scope":"fast"}}),
                json!({"timestamp":"2026-09-04T00:00:00Z","passed":false,"duration_secs":1}),
                json!({"timestamp":"2026-09-05T00:00:00Z","passed":true,"duration_secs":1,"coverage":fast}),
            ],
            3,
        ));
        let value = serde_json::to_value(&report).expect("json");
        assert_eq!(value["ciTrend"], json!([true, false, true]));
        assert_eq!(
            value["ciTrendCoverage"],
            json!([fast, null, {"scope":"full"}])
        );
        assert_eq!(
            value["ciTrendNoChecks"][0]["coverage"],
            json!({"scope":"fast"})
        );
        let human = ci_trend_human_line(&report);
        let positions = [
            "(quick check)",
            "(scope not recorded)",
            "(quick check since main (1a2b3c4))",
        ]
        .map(|text| human.find(text).expect(&human));
        assert!(positions.is_sorted(), "{human}");
        assert!(!human.contains("full run"), "{human}");
    }

    #[test]
    fn audit_ci_trend_text_keeps_time_order_across_both_kinds() {
        let report = report_from_projection(project_rows(
            &[
                json!({"timestamp":"2026-09-01T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-0","no_checks":"documents-only"}),
                json!({"timestamp":"2026-09-02T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"real-1"}),
                json!({"timestamp":"2026-09-03T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-2","no_checks":"ignored-paths-only"}),
                json!({"timestamp":"2026-09-04T00:00:00Z","passed":false,"duration_secs":1,"tx_id":"real-3"}),
            ],
            10,
        ));
        let human = ci_trend_human_line(&report);
        let positions = [
            "NO CHECKS (documents-only)",
            "PASS",
            "NO CHECKS (ignored-paths-only)",
            "FAIL",
        ]
        .map(|text| human.find(text).expect(&human));
        assert!(positions.is_sorted(), "{human}");
        assert!(!report.ci_trend_no_checks_truncated);
    }

    #[test]
    fn audit_ci_trend_all_no_checks_shows_them_and_counts_as_body() {
        let projection = project_rows(
            &[
                json!({"timestamp":"2026-09-01T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-empty","no_checks":""}),
                json!({"timestamp":"2026-09-02T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-raw","no_checks":"SECRET raw log text"}),
                json!({"timestamp":"2026-09-03T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"nc-docs","no_checks":"documents-only"}),
            ],
            10,
        );
        let report = report_from_projection(projection);
        assert!(report.ci_trend.is_empty());
        assert_eq!(report.ci_trend_no_checks.len(), 3);
        let reasons: Vec<&str> = report
            .ci_trend_no_checks
            .iter()
            .map(|item| item.reason.as_str())
            .collect();
        assert_eq!(reasons, ["documents-only", "unknown", "unknown"]);
        assert!(!report.ci_trend_no_checks_truncated);
        assert!(report_has_human_body(&report));
        let human = ci_trend_human_line(&report);
        assert!(!human.contains("No history yet."), "{human}");
        assert!(!human.contains("SECRET"), "{human}");
        assert!(!human.contains("PASS"), "{human}");
        assert!(!human.contains("FAIL"), "{human}");
        let unknown_at = human.find("NO CHECKS (unknown)").expect(&human);
        let docs_at = human.find("NO CHECKS (documents-only)").expect(&human);
        assert!(unknown_at < docs_at, "{human}");
        let value = serde_json::to_value(&report).expect("json");
        assert_eq!(value["ciTrend"].as_array().map(Vec::len), Some(0));
        assert_eq!(value["ciTrendNoChecks"].as_array().map(Vec::len), Some(3));
        assert!(value.get("ciTrendNoChecksTruncated").is_none());
        assert!(!value.to_string().contains("SECRET"));
    }

    #[test]
    fn audit_ci_history_non_string_no_checks_marker_is_malformed() {
        let text = r#"[{"timestamp":"2026-09-01T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"bad","no_checks":5}]"#;
        assert!(crate::verify::results::parse_verify_history(text).is_err());
        assert!(ci_trend_human_line(&empty_audit_report(true)).contains("ciTrendCorrupt"));
    }

    #[test]
    fn audit_history_error_is_not_silent_empty() {
        let mut report = empty_audit_report(false);
        report.completeness = Some(crate::impact::budget::completeness_for_error(
            500,
            None,
            crate::impact::budget::CompletenessFilter::Unfiltered,
            Some(45),
        ));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["hotspots"].as_array().map(Vec::len), Some(0));
        assert_eq!(json["completeness"]["stop"], "error");
        assert!(
            json["completeness"].get("commitsWalked").is_none(),
            "error must omit commitsWalked: {json}"
        );
    }

    #[test]
    fn audit_budget_emits_completeness() {
        let mut report = empty_audit_report(false);
        report.completeness = crate::impact::budget::completeness_for_walk(
            crate::impact::budget::HistoryWalkStop::Budget,
            500,
            4,
            None,
            crate::impact::budget::CompletenessFilter::Unfiltered,
            Some("deadbeef".to_string()),
            Some(45),
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["completeness"]["stop"], "budget");
        assert!(
            json["completeness"]["commitsWalked"].as_u64().unwrap()
                < json["completeness"]["commitsRequested"].as_u64().unwrap()
        );
        assert!(json.get("hotspots").is_some(), "hotspots sibling required");
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_completeness_for_overall__stage_in_storage_velocity_federated_churn_hotspots_ci_trend_recent()
     {
        for stage in [
            "storage",
            "velocity",
            "federated",
            "churn",
            "hotspots",
            "ci_trend",
            "recent",
        ] {
            let c = completeness_for_overall(CompletenessStop::Budget, Some(25), stage);
            let v = serde_json::to_value(&c).expect("json");
            assert_eq!(v["scope"], "overall");
            assert_eq!(v["stage"], stage);
            assert_eq!(v["stop"], "budget");
            assert_eq!(v["budgetSecs"], 25);
            assert!(v.get("filter").is_none());
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_pipeline_stage_slugs__appear_in_agent_output_contract() {
        let contract = include_str!("../../docs/agent-output-contract.md");
        for slug in [
            "storage",
            "velocity",
            "federated",
            "churn",
            "hotspots",
            "ci_trend",
            "recent",
        ] {
            assert!(
                contract.contains(&format!("`{slug}`")),
                "agent-output-contract must name audit pipeline slug {slug}"
            );
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_unscoped__overall_stop_not_overwritten_by_later_history_object() {
        let overall = completeness_for_overall(CompletenessStop::Budget, Some(25), "storage");
        let kept = keep_or_set_overall(
            Some(overall.clone()),
            CompletenessStop::Budget,
            25,
            "hotspots",
        )
        .expect("keep");
        assert!(is_overall_stop(&kept));
        assert_eq!(kept.stage.as_deref(), Some("storage"));
        let history = completeness_for_walk(
            HistoryWalkStop::Budget,
            500,
            4,
            None,
            CompletenessFilter::Unfiltered,
            None,
            Some(45),
        );
        let overwritten = keep_or_set_overall(history, CompletenessStop::Budget, 25, "hotspots")
            .expect("overwrite history");
        assert!(is_overall_stop(&overwritten));
        assert_eq!(overwritten.stage.as_deref(), Some("hotspots"));
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_unscoped__completeness_history_only_copy_omits_scope() {
        let c = completeness_for_walk(
            HistoryWalkStop::Budget,
            500,
            4,
            None,
            CompletenessFilter::Unfiltered,
            Some("deadbeef".into()),
            Some(45),
        )
        .expect("history");
        let v = serde_json::to_value(&c).expect("json");
        assert!(v.get("scope").is_none(), "{v}");
        assert_eq!(v["stop"], "budget");
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_unscoped__overall_stop_during_walk__stage_hotspots() {
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let cancel = AtomicBool::new(false);
        let during = audit_completeness_after_walk(
            HistoryWalkStop::Budget,
            500,
            4,
            None,
            None,
            45,
            Some(expired),
            25,
            &cancel,
        )
        .expect("overall");
        assert!(is_overall_stop(&during));
        assert_eq!(during.stage.as_deref(), Some("hotspots"));
        let post_walk = audit_completeness_after_walk(
            HistoryWalkStop::Complete,
            500,
            500,
            None,
            None,
            45,
            Some(expired),
            25,
            &cancel,
        );
        assert!(
            post_walk.is_none() || !is_overall_stop(post_walk.as_ref().unwrap()),
            "complete walk + overall fire is the ci_trend gate, not hotspots: {post_walk:?}"
        );
        let idle = AtomicBool::new(false);
        assert!(!should_eprint_walk_stop(Some(expired), &idle));
        assert!(should_eprint_walk_stop(None, &idle));
        let line = audit_overall_stop_line("hotspots", CompletenessStop::Budget);
        assert_eq!(line, "Audit stopped: overall budget (hotspots).");
        let post = audit_overall_stop_line("ci_trend", CompletenessStop::Budget);
        assert_eq!(post, "Audit stopped: overall budget (ci_trend).");
        let recent = audit_overall_stop_line("recent", CompletenessStop::Budget);
        assert_eq!(recent, "Audit stopped: overall budget (recent).");
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_unscoped__overall_stop__does_not_eprint_history_walk_stopped() {
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        assert!(!should_eprint_walk_stop(
            Some(expired),
            &AtomicBool::new(false)
        ));
    }

    #[test]
    #[allow(non_snake_case)]
    #[serial_test::serial(cwd)]
    fn audit_unscoped__overall_expired__emits_json_with_scope_overall() {
        use crate::tests::DirGuard;
        use std::fs;
        use std::process::Command;
        use std::sync::atomic::AtomicBool;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "t@t.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join("README.md"), "one\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "first"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let _guard = DirGuard::new(root);
        let mut buf = Vec::new();
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        execute_ledger_audit_in(
            None,
            false,
            3,
            0,
            true,
            None,
            AuditRunOpts {
                cancel: Some(Arc::new(AtomicBool::new(false))),
                overall_deadline_override: Some(expired),
            },
            Some(&mut buf),
        )
        .expect("exit 0");
        let stdout = String::from_utf8_lossy(&buf);
        let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
        assert!(v.get("schemaVersion").is_none(), "{v}");
        assert_eq!(v["completeness"]["scope"], "overall");
        assert_eq!(v["completeness"]["stage"], "storage");
        assert_eq!(v["completeness"]["stop"], "budget");
        assert_eq!(v["completeness"]["budgetSecs"], 25);
        assert_eq!(v["hotspots"].as_array().map(Vec::len), Some(0));
        assert_eq!(v["churn"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    #[allow(non_snake_case)]
    #[serial_test::serial(cwd)]
    fn audit_unscoped__skip_open_expired__stage_storage() {
        use crate::tests::DirGuard;
        use std::fs;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "t@t.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join("README.md"), "one\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "first"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let _guard = DirGuard::new(root);
        let mut buf = Vec::new();
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        execute_ledger_audit_in(
            None,
            false,
            3,
            0,
            true,
            Some(0),
            AuditRunOpts {
                cancel: Some(Arc::new(AtomicBool::new(false))),
                overall_deadline_override: Some(expired),
            },
            Some(&mut buf),
        )
        .expect("exit 0");
        let v: serde_json::Value =
            serde_json::from_str(String::from_utf8_lossy(&buf).trim()).expect("json");
        assert_eq!(v["completeness"]["stage"], "storage");
        assert_eq!(v["completeness"]["scope"], "overall");
    }

    #[test]
    #[allow(non_snake_case)]
    #[serial_test::serial(cwd)]
    fn audit_unscoped_human__overall_stop__prints_audit_stopped_overall_budget() {
        use crate::tests::DirGuard;
        use std::fs;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "t@t.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join("README.md"), "one\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "first"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let _guard = DirGuard::new(root);
        let mut buf = Vec::new();
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        execute_ledger_audit_in(
            None,
            false,
            3,
            0,
            false,
            None,
            AuditRunOpts {
                cancel: Some(Arc::new(AtomicBool::new(false))),
                overall_deadline_override: Some(expired),
            },
            Some(&mut buf),
        )
        .expect("exit 0");
        let human = String::from_utf8_lossy(&buf);
        assert!(
            human.contains("Audit stopped: overall budget (storage)."),
            "{human}"
        );
        assert!(
            !human.contains("None."),
            "skip-open human must not look like an empty repo: {human}"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    #[serial_test::serial(cwd)]
    fn audit_unscoped__skip_open_cancel__stage_storage_stop_cancelled() {
        use crate::tests::DirGuard;
        use std::fs;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "t@t.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join("README.md"), "one\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "first"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let _guard = DirGuard::new(root);
        let mut buf = Vec::new();
        execute_ledger_audit_in(
            None,
            false,
            3,
            0,
            true,
            Some(0),
            AuditRunOpts {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                overall_deadline_override: None,
            },
            Some(&mut buf),
        )
        .expect("exit 0");
        let stdout = String::from_utf8_lossy(&buf);
        let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
        assert!(v.get("schemaVersion").is_none(), "{v}");
        assert_eq!(v["completeness"]["scope"], "overall");
        assert_eq!(v["completeness"]["stage"], "storage");
        assert_eq!(v["completeness"]["stop"], "cancelled");
        assert!(v["completeness"].get("budgetSecs").is_none(), "{v}");
        assert_eq!(v["hotspots"].as_array().map(Vec::len), Some(0));
        assert_eq!(v["churn"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    #[allow(non_snake_case)]
    #[serial_test::serial(cwd)]
    fn audit_unscoped_human__skip_open_cancel__prints_cancelled_not_budget() {
        use crate::tests::DirGuard;
        use std::fs;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "t@t.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join("README.md"), "one\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "first"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let _guard = DirGuard::new(root);
        let mut buf = Vec::new();
        execute_ledger_audit_in(
            None,
            false,
            3,
            0,
            false,
            Some(0),
            AuditRunOpts {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                overall_deadline_override: None,
            },
            Some(&mut buf),
        )
        .expect("exit 0");
        let human = String::from_utf8_lossy(&buf);
        assert!(
            human.contains("Audit stopped: cancelled (storage)."),
            "{human}"
        );
        assert!(
            !human.contains("overall budget"),
            "cancel skip-open must not print budget copy: {human}"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    #[serial_test::serial(cwd)]
    fn audit_unscoped__cancel_after_storage__emits_scope_overall_stop_cancelled() {
        use crate::state::layout::Layout;
        use crate::state::storage::StorageManager;
        use crate::tests::DirGuard;
        use camino::Utf8Path;
        use std::fs;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "t@t.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join("README.md"), "one\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "first"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let _guard = DirGuard::new(root);
        let utf = Utf8Path::from_path(root).expect("utf8");
        let layout = Layout::from_roots(utf, utf.join(".ledgerful"));
        layout.ensure_state_dir().unwrap();
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
        let storage = StorageManager::open_read_only_sqlite_only(&layout).expect("ro");
        let report = gather_audit_data(
            &storage,
            false,
            3,
            0,
            crate::config::model::Config::default(),
            Arc::new(AtomicBool::new(true)),
            Some(Instant::now() + Duration::from_secs(60)),
            25,
        )
        .expect("emit");
        let c = report.completeness.expect("completeness");
        assert!(is_overall_stop(&c));
        assert_eq!(c.stop, CompletenessStop::Cancelled);
        assert_eq!(c.stage.as_deref(), Some("velocity"));
    }

    #[test]
    #[allow(non_snake_case)]
    #[serial_test::serial(cwd)]
    fn audit_unscoped__future_instant_entry__emits_scope_overall_under_5s() {
        use crate::tests::DirGuard;
        use std::fs;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "t@t.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join("README.md"), "one\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "first"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let _guard = DirGuard::new(root);
        let mut buf = Vec::new();
        // Time the emit only: the git fixture above is setup, not the subject (0626).
        let started = Instant::now();
        execute_ledger_audit_in(
            None,
            false,
            3,
            0,
            true,
            None,
            AuditRunOpts {
                cancel: Some(Arc::new(AtomicBool::new(false))),
                overall_deadline_override: Some(Instant::now() + Duration::from_millis(1)),
            },
            Some(&mut buf),
        )
        .expect("emit");
        let elapsed = started.elapsed();
        assert!(
            elapsed <= Duration::from_secs(5),
            "1ms Instant must emit in ≤5s (emit only), took {elapsed:?}"
        );
        let stdout = String::from_utf8_lossy(&buf);
        let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
        assert_eq!(v["completeness"]["scope"], "overall");
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_stderr_token__overall_stop__audit_stopped_overall_budget() {
        assert_eq!(AUDIT_BUDGET_WARN, "audit stopped: overall budget");
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_timeout_zero__disables_overall_wall_clock() {
        assert_eq!(resolve_audit_overall_budget_secs(Some(0), 25), 0);
        assert!(!overall_deadline_fired(None));
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_unscoped__hotspot_query__overall_instant__skips_unindexed_complexity_fallback() {
        let idle = Arc::new(AtomicBool::new(false));
        let with_instant = unscoped_audit_hotspot_query(
            500,
            3,
            30,
            45,
            Some(Instant::now() + Duration::from_secs(25)),
            Arc::clone(&idle),
        );
        assert!(
            with_instant.skip_unindexed_complexity_fallback,
            "overall Instant must skip the unindexed symbols gap query"
        );
        let without = unscoped_audit_hotspot_query(500, 3, 30, 45, None, idle);
        assert!(!without.skip_unindexed_complexity_fallback);
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_overall_stop_line__cancelled_vs_budget__locked_copy() {
        let cancelled = audit_overall_stop_line("storage", CompletenessStop::Cancelled);
        assert_eq!(cancelled, "Audit stopped: cancelled (storage).");
        assert!(!cancelled.contains("overall budget"), "{cancelled}");
        let budget = audit_overall_stop_line("storage", CompletenessStop::Budget);
        assert_eq!(budget, "Audit stopped: overall budget (storage).");
        let error = audit_overall_stop_line("hotspots", CompletenessStop::Error);
        assert_eq!(error, "Audit stopped: overall budget (hotspots).");
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_completeness_after_walk__cancelled_no_instant__overall_cancelled_hotspots() {
        let cancel = AtomicBool::new(true);
        let overall = audit_completeness_after_walk(
            HistoryWalkStop::Cancelled,
            500,
            4,
            None,
            None,
            45,
            None,
            0,
            &cancel,
        )
        .expect("overall");
        assert!(is_overall_stop(&overall));
        assert_eq!(overall.stop, CompletenessStop::Cancelled);
        assert_eq!(overall.stage.as_deref(), Some("hotspots"));
        assert!(overall.budget_secs.is_none());
        assert!(!should_eprint_walk_stop(None, &cancel));
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_completeness_after_walk__history_budget_no_instant__history_only() {
        let idle = AtomicBool::new(false);
        let history = audit_completeness_after_walk(
            HistoryWalkStop::Budget,
            500,
            4,
            None,
            None,
            45,
            None,
            25,
            &idle,
        )
        .expect("history");
        assert!(!is_overall_stop(&history));
        assert_eq!(history.stop, CompletenessStop::Budget);
        let v = serde_json::to_value(&history).expect("json");
        assert!(v.get("scope").is_none(), "{v}");
        assert!(should_eprint_walk_stop(None, &idle));
    }

    #[test]
    #[allow(non_snake_case)]
    fn audit_unscoped__omitted_timeout__uses_overall_default_not_history_only() {
        assert_eq!(resolve_audit_overall_budget_secs(None, 25), 25);
        assert_eq!(
            crate::impact::budget::resolve_history_budget_secs(None, 45),
            45
        );
    }

    fn with_changed_files_fixture(
        f: impl FnOnce(&crate::ledger::TransactionManager, &crate::ledger::db::LedgerDb<'_>, &str, &str),
    ) {
        with_changed_files_fixture_setup(|_| {}, f);
    }

    fn with_changed_files_fixture_setup(
        extra: impl FnOnce(&mut crate::ledger::TransactionManager),
        f: impl FnOnce(&crate::ledger::TransactionManager, &crate::ledger::db::LedgerDb<'_>, &str, &str),
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("ledger.db");
        let mut storage =
            crate::state::storage::StorageManager::init(&db_path).expect("init storage");
        let mut manager = crate::ledger::TransactionManager::new(
            &mut storage,
            tmp.path().to_path_buf(),
            crate::config::model::Config::default(),
        );
        let file_path = "src/commands/configure.rs";
        let snapshot_id = {
            let conn = manager.get_connection();
            conn.execute(
                "INSERT INTO snapshots (timestamp, head_hash, branch_name, is_clean, packet_json)
                 VALUES ('2026-09-12T00:00:00Z', 'deadbeef', 'main', 1, '{}')",
                [],
            )
            .expect("insert snapshot");
            conn.last_insert_rowid()
        };
        manager
            .get_connection()
            .execute(
                "INSERT INTO changed_files (snapshot_id, path, status, is_staged) VALUES (?1, ?2, 'MODIFIED', 1)",
                rusqlite::params![snapshot_id, file_path],
            )
            .expect("insert changed_files");

        let track_tx = manager
            .start_change(crate::ledger::TransactionRequest {
                category: crate::ledger::types::Category::Bugfix,
                entity: "0319-fixture-track".to_string(),
                ..Default::default()
            })
            .expect("start track tx");
        manager
            .commit_change(
                track_tx.clone(),
                crate::ledger::CommitRequest {
                    summary: "fixture track commit".to_string(),
                    reason: "Co-authored-by: Cursor <cursoragent@cursor.com>".to_string(),
                    risk: Some("HIGH".to_string()),
                    snapshot_id: Some(snapshot_id),
                    ..Default::default()
                },
                false,
            )
            .expect("commit track tx");

        let neighbor_tx = manager
            .start_change(crate::ledger::TransactionRequest {
                category: crate::ledger::types::Category::Docs,
                entity: "src/commands/other.rs".to_string(),
                ..Default::default()
            })
            .expect("start neighbor");
        manager
            .commit_change(
                neighbor_tx,
                crate::ledger::CommitRequest {
                    summary: "neighbor".to_string(),
                    reason: "Store a substantive why.".to_string(),
                    risk: Some("TRIVIAL".to_string()),
                    ..Default::default()
                },
                false,
            )
            .expect("commit neighbor");

        extra(&mut manager);

        let db = crate::ledger::db::LedgerDb::new(manager.get_connection());
        f(&manager, &db, &track_tx, file_path);
    }

    #[test]
    fn audit_exact_includes_changed_files_track_entity() {
        with_changed_files_fixture(|manager, db, track_id, file_path| {
            let payload = audit_entity_payload(manager, db, file_path, Some(file_path), 20, 0)
                .expect("payload");
            let exact = payload
                .exact
                .iter()
                .find(|e| e.tx_id == track_id)
                .unwrap_or_else(|| panic!("expected track tx in exact: {:?}", payload.exact));
            assert_eq!(
                exact.match_basis.as_deref(),
                Some("changed_files"),
                "track-slug TX must join via changed_files"
            );
            assert_eq!(exact.reason_kind.as_deref(), Some("trailer"));

            let v = serde_json::to_value(&payload).expect("serialize {exact, related}");
            assert!(
                v.get("exact").is_some() && v.get("related").is_some(),
                "{v}"
            );
            let item = v["exact"]
                .as_array()
                .expect("exact")
                .iter()
                .find(|e| e["txId"] == track_id)
                .unwrap_or_else(|| panic!("expected track tx in exact JSON: {v}"));
            assert_eq!(item["matchBasis"], "changed_files");
            assert_eq!(item["reasonKind"], "trailer");
            assert_eq!(item["riskSource"], "category");
            assert!(
                item.get("match_basis").is_none(),
                "audit JSON must be camelCase: {item}"
            );
            assert!(
                item.get("reason_kind").is_none(),
                "audit JSON must be camelCase: {item}"
            );
        });
    }

    #[test]
    fn audit_related_is_directory_not_changed_file() {
        with_changed_files_fixture(|manager, db, track_id, file_path| {
            let payload = audit_entity_payload(manager, db, file_path, Some(file_path), 20, 0)
                .expect("payload");
            assert!(
                payload
                    .exact
                    .iter()
                    .all(|e| e.entity != "src/commands/other.rs"),
                "directory neighbor must not be exact"
            );
            let related = payload
                .related
                .iter()
                .find(|e| e.entity == "src/commands/other.rs")
                .expect("neighbor in related");
            assert_eq!(related.match_basis.as_deref(), Some("directory"));
            assert!(
                payload.related.iter().all(|e| e.tx_id != track_id),
                "exact tx must be filtered from related"
            );

            let v = serde_json::to_value(&payload).expect("serialize {exact, related}");
            let related_json = v["related"]
                .as_array()
                .expect("related")
                .iter()
                .find(|e| e["entity"] == "src/commands/other.rs")
                .unwrap_or_else(|| panic!("expected neighbor in related JSON: {v}"));
            assert_eq!(related_json["matchBasis"], "directory");
        });
    }

    #[test]
    fn audit_match_basis_omitted_on_non_file_entity() {
        with_changed_files_fixture(|manager, db, track_id, _file_path| {
            let payload = audit_entity_payload(manager, db, "0319-fixture-track", None, 20, 0)
                .expect("payload");
            let exact = payload
                .exact
                .iter()
                .find(|e| e.tx_id == track_id)
                .expect("track slug exact");
            assert!(
                exact.match_basis.is_none(),
                "non-file audit must omit matchBasis"
            );
            let v = serde_json::to_value(&payload).expect("json");
            let item = v["exact"]
                .as_array()
                .expect("exact")
                .iter()
                .find(|e| e["txId"] == track_id)
                .expect("track json");
            assert!(
                item.get("matchBasis").is_none(),
                "non-file audit JSON must omit matchBasis: {item}"
            );
        });
    }

    #[test]
    fn audit_offset_limit_applies_to_changed_files_union() {
        let second_id = std::cell::RefCell::new(String::new());
        with_changed_files_fixture_setup(
            |manager| {
                let snapshot_id: i64 = manager
                    .get_connection()
                    .query_row(
                        "SELECT snapshot_id FROM transactions WHERE entity = '0319-fixture-track'",
                        [],
                        |row| row.get(0),
                    )
                    .expect("first snapshot");
                let second = manager
                    .start_change(crate::ledger::TransactionRequest {
                        category: crate::ledger::types::Category::Bugfix,
                        entity: "0319-fixture-track-b".to_string(),
                        ..Default::default()
                    })
                    .expect("start second");
                manager
                    .commit_change(
                        second.clone(),
                        crate::ledger::CommitRequest {
                            summary: "second track commit".to_string(),
                            reason: "Co-authored-by: Cursor <cursoragent@cursor.com>".to_string(),
                            risk: Some("HIGH".to_string()),
                            snapshot_id: Some(snapshot_id),
                            ..Default::default()
                        },
                        false,
                    )
                    .expect("commit second");
                *second_id.borrow_mut() = second;
            },
            |manager, db, track_id, file_path| {
                let second = second_id.borrow();
                let page0 = audit_entity_payload(manager, db, file_path, Some(file_path), 1, 0)
                    .expect("page0");
                let page1 = audit_entity_payload(manager, db, file_path, Some(file_path), 1, 1)
                    .expect("page1");
                assert_eq!(page0.exact.len(), 1, "offset 0 limit 1");
                assert_eq!(page1.exact.len(), 1, "offset 1 limit 1 on the union");
                assert_ne!(
                    page0.exact[0].tx_id, page1.exact[0].tx_id,
                    "pages must be distinct union slices"
                );
                let ids: std::collections::HashSet<_> = page0
                    .exact
                    .iter()
                    .chain(page1.exact.iter())
                    .map(|e| e.tx_id.as_str())
                    .collect();
                assert!(
                    ids.contains(track_id) && ids.contains(second.as_str()),
                    "union paging must include both changed_files TXs: {ids:?}"
                );
            },
        );
    }

    #[test]
    fn audit_related_excludes_exact_ids_outside_page() {
        let entity_exact_id = std::cell::RefCell::new(String::new());
        with_changed_files_fixture_setup(
            |manager| {
                let entity_exact = manager
                    .start_change(crate::ledger::TransactionRequest {
                        category: crate::ledger::types::Category::Bugfix,
                        entity: "src/commands/configure.rs".to_string(),
                        ..Default::default()
                    })
                    .expect("start entity-exact");
                manager
                    .commit_change(
                        entity_exact.clone(),
                        crate::ledger::CommitRequest {
                            summary: "entity-exact file commit".to_string(),
                            reason: "Store a substantive why.".to_string(),
                            risk: Some("HIGH".to_string()),
                            ..Default::default()
                        },
                        false,
                    )
                    .expect("commit entity-exact");
                *entity_exact_id.borrow_mut() = entity_exact;
            },
            |manager, db, track_id, file_path| {
                let entity_exact = entity_exact_id.borrow();
                let all = audit_entity_payload(manager, db, file_path, Some(file_path), 20, 0)
                    .expect("all");
                let exact_ids: std::collections::HashSet<_> =
                    all.exact.iter().map(|e| e.tx_id.as_str()).collect();
                assert!(
                    exact_ids.contains(track_id) && exact_ids.contains(entity_exact.as_str()),
                    "union must include changed_files + entity-exact: {exact_ids:?}"
                );
                assert!(
                    all.related
                        .iter()
                        .any(|e| e.entity == "src/commands/other.rs"),
                    "directory neighbor must remain related on the unpaged union"
                );
                let page0 = audit_entity_payload(manager, db, file_path, Some(file_path), 1, 0)
                    .expect("page0");
                let page1 = audit_entity_payload(manager, db, file_path, Some(file_path), 1, 1)
                    .expect("page1");
                assert_eq!(page0.exact.len(), 1);
                assert_eq!(page1.exact.len(), 1);
                assert_ne!(page0.exact[0].tx_id, page1.exact[0].tx_id);
                for (label, page) in [("page0", &page0), ("page1", &page1)] {
                    let leaked: Vec<_> = page
                        .related
                        .iter()
                        .filter(|e| exact_ids.contains(e.tx_id.as_str()))
                        .map(|e| e.tx_id.as_str())
                        .collect();
                    assert!(
                        leaked.is_empty(),
                        "{label} related must exclude every exact tx_id (including off-page): {leaked:?}"
                    );
                }
            },
        );
    }
}
