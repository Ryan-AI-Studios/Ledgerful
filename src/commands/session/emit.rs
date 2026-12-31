//! Human / JSON emit for session briefing.

use super::packet::{
    SESSION_HOTSPOT_COMMITS_CAP, SESSION_HOTSPOT_DAYS, SESSION_HOTSPOT_LIMIT, SessionEnvelope,
};
use crate::impact::budget::{
    AnalysisCompleteness, CompletenessStop, HOTSPOTS_BUDGET_WARN, is_overall_stop,
};
use miette::Result;

/// Stderr token only when session hotspot completeness is an overall budget stop.
/// `format_human` never includes this string.
pub(crate) fn session_hotspots_budget_warn(
    completeness: Option<&AnalysisCompleteness>,
) -> Option<&'static str> {
    completeness
        .filter(|c| is_overall_stop(c) && c.stop == CompletenessStop::Budget)
        .map(|_| HOTSPOTS_BUDGET_WARN)
}

pub(crate) fn emit_session(envelope: &SessionEnvelope, json: bool) -> Result<()> {
    if let Some(token) = session_hotspots_budget_warn(envelope.hotspots.completeness.as_ref()) {
        eprintln!("{token}");
    }
    if json {
        let out = serde_json::to_string_pretty(envelope)
            .map_err(|e| miette::miette!("Failed to serialize session: {e}"))?;
        println!("{out}");
    } else {
        print_human(envelope);
    }
    Ok(())
}

/// Says what was searched: a count of 0 is true only for this window.
fn hotspots_line(envelope: &SessionEnvelope) -> String {
    let provenance = &envelope.hotspots.provenance;
    let days = provenance.days_requested.unwrap_or(SESSION_HOTSPOT_DAYS);
    let commits = provenance
        .commits_requested
        .unwrap_or(SESSION_HOTSPOT_COMMITS_CAP as u64);
    let limit = provenance.limit.unwrap_or(SESSION_HOTSPOT_LIMIT as u64);
    format!(
        "  hotspots: {} files changed in the last {days} days (newest {commits} commits at most, tests excluded, top {limit})",
        envelope.hotspots.files.len()
    )
}

/// Ten-line human summary. Must not parse as JSON (0093).
pub(crate) fn format_human(envelope: &SessionEnvelope) -> String {
    let dirty_display = if envelope.git.dirty_paths.is_empty() {
        "(none)".to_string()
    } else {
        envelope.git.dirty_paths.join(", ")
    };
    let next_display = envelope
        .next
        .first()
        .cloned()
        .unwrap_or_else(|| "(none)".to_string());
    let branch = if envelope.git.branch.is_empty() {
        "(unknown)"
    } else {
        envelope.git.branch.as_str()
    };
    let head = if envelope.git.head.is_empty() {
        "(unknown)"
    } else {
        envelope.git.head.as_str()
    };
    let risk = if envelope.change_context.risk_level.is_empty() {
        "(none)"
    } else {
        envelope.change_context.risk_level.as_str()
    };
    let drift = match envelope.ledger.unaudited_drift {
        Some(count) => count.to_string(),
        None => "unknown".to_string(),
    };
    let ledger = match envelope.ledger.pending_count {
        Some(count) => format!("{count} pending, {drift} drift"),
        None => "the open transactions could not be read".to_string(),
    };
    [
        "Ledgerful session".to_string(),
        format!("  git: {branch} {head} dirty {}", envelope.git.dirty_count),
        format!("  dirty: {dirty_display}"),
        format!("  ledger: {ledger}  workRoot={}", envelope.ledger.work_root),
        format!("  collisions: {}", envelope.ledger.collisions.len()),
        format!(
            "  doctor: ready={} block={} warn={} info={}",
            envelope.doctor.ready_for_publish,
            envelope.doctor.block,
            envelope.doctor.warn,
            envelope.doctor.info
        ),
        format!(
            "  change-context: {} risk={} readSet {}/{} capped={}",
            envelope.change_context.status,
            risk,
            envelope.change_context.read_set.len(),
            envelope.change_context.read_set_total_candidates,
            envelope.change_context.read_set_capped
        ),
        hotspots_line(envelope),
        format!(
            "  impactCache: present={} validForHead={} treeClean={}",
            envelope.impact_cache.present,
            envelope.impact_cache.valid_for_head,
            envelope.impact_cache.tree_clean
        ),
        format!("  next: {next_display}"),
    ]
    .join("\n")
}

fn print_human(envelope: &SessionEnvelope) {
    println!("{}", format_human(envelope));
}
