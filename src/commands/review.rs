//! Agent `review` command (0304). Range-correct git + impact join.
//!
//! Does **not** call `build_change_context` / `--base-ref` (those diff
//! `base…HEAD`). Does **not** rewrite `latest-impact.json`.

use crate::commands::change_context::affected_symbols;
use crate::commands::release::pins::{GITHUB_API_BASE, GITHUB_API_VERSION};
use crate::commands::scan::{
    compute_pr_scan_test_gaps, files_changed_between, parse_pr_range, resolve_commit_oid,
};
use crate::config::model::{Config, ReviewConfig};
use crate::git::repo::{get_head_info, merge_base_of, open_repo};
use crate::git::{ChangeType, FileChange, RepoSnapshot};
use crate::impact::budget::{
    AnalysisCompleteness, CompletenessScope, CompletenessStop, REVIEW_BUDGET_WARN,
    completeness_for_overall, is_overall_stop, poll_overall_stop, resolve_review_budget_secs,
};
use crate::impact::enrichment::affected_flows::{
    AffectedFlowsOpts, AffectedFlowsReport, compute_pr_affected_flows_soft, mark_unread_range,
};
use crate::impact::enrichment::test_gaps::TestGapsReport;
use crate::ledger::db::LedgerDb;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use crate::verify::results::{VERIFY_HISTORY, VerifyHistoryRecord, parse_verify_history};
use crate::verify::run_coverage::{RunCoverage, coverage_label};
use globset::{Glob, GlobSet, GlobSetBuilder};
use miette::Result;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

pub const REVIEW_SCHEMA_VERSION: u32 = 1;
pub const REVIEW_KIND: &str = "review";
pub const REVIEW_ANALYSIS_MODE: &str = "range";

const MAX_REQUIREMENTS_PATHS: usize = 8;
const MAX_REQUIREMENT_ITEMS: usize = 20;
const MAX_REQUIREMENT_TEXT: usize = 2048;
const MAX_FILES_CHANGED: usize = 200;
const MAX_FILES_CLASSIFIED: usize = 100;
const MAX_AFFECTED_SYMBOLS: usize = 5;
const MAX_PRIOR_DECISIONS: usize = 10;
const MAX_CLAIMS: usize = 10;
const MAX_FINDINGS: usize = 20;
const MAX_CI: usize = 10;
const MAX_CONTRACTS: usize = 20;
const MAX_SEARCH_STEMS: usize = 3;
const PRIOR_DECISIONS_RANK: &str = "substantive-path-overlap";

#[derive(Debug, Clone, Default)]
pub struct ReviewOpts {
    pub range: String,
    pub json: bool,
    pub requirements: Vec<String>,
    pub id: Option<String>,
    pub timeout: Option<u64>,
    /// Append stem-only ledger rows after exact path hits.
    pub include_mentions: bool,
    /// Test injection. CLI leaves `None`; `execute_review_in` installs Ctrl-C.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Test injection. CLI leaves `None`.
    pub overall_deadline_override: Option<Instant>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewEnvelope {
    pub schema_version: u32,
    pub kind: String,
    pub analysis_mode: String,
    pub range: String,
    pub base_ref: String,
    pub head_ref: String,
    pub files_changed: Vec<ReviewFileChange>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files_changed_truncated: bool,
    pub blast: ReviewBlast,
    pub affected_symbols: Vec<String>,
    pub tests: ReviewTests,
    pub contracts: ReviewContracts,
    pub promised_requirements: ReviewRequirements,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requirements_files_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_intended: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_unexpected: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files_intended_truncated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files_unexpected_truncated: bool,
    pub prior_decisions: Vec<ReviewDecision>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prior_decisions_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_decisions_rank: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_decisions_omitted: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prior_decisions_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_decisions_mentions_omitted: Option<u32>,
    pub implementation_claims: Vec<ReviewDecision>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implementation_claims_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation_claims_rank: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation_claims_omitted: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implementation_claims_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation_claims_mentions_omitted: Option<u32>,
    pub unresolved_findings: ReviewFindings,
    pub ci_evidence: ReviewCiEvidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinated: Option<ReviewCoordinated>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completeness: Option<AnalysisCompleteness>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFileChange {
    pub path: String,
    pub change_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewBlast {
    pub status: String,
    pub files_scanned: usize,
    pub files_total: usize,
    pub files_capped: bool,
    pub nodes: usize,
    pub edges: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Impact blast notes. Omitted when empty. Not merged into `reason`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub honesty_notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTests {
    pub status: String,
    pub exercising: Vec<String>,
    pub untested: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewContracts {
    pub status: String,
    pub items: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewRequirements {
    pub status: String,
    pub items: Vec<ReviewRequirementItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewRequirementItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub source: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDecision {
    pub tx_id: String,
    pub summary: String,
    pub category: String,
    pub committed_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlapping_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mention_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFindings {
    pub status: String,
    pub items: Vec<ReviewFindingItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFindingItem {
    pub source: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCiEvidence {
    pub status: String,
    pub items: Vec<ReviewCiItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_head: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub historical: Vec<ReviewCiItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub historical_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub no_checks: Vec<ReviewCiNoCheckItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_checks_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub historical_no_checks: Vec<ReviewCiNoCheckItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub historical_no_checks_truncated: bool,
}

impl Default for ReviewCiEvidence {
    fn default() -> Self {
        Self {
            status: "unavailable".to_string(),
            items: Vec::new(),
            truncated: false,
            bound_head: None,
            historical: Vec::new(),
            historical_truncated: false,
            no_checks: Vec::new(),
            no_checks_truncated: false,
            historical_no_checks: Vec::new(),
            historical_no_checks_truncated: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCiNoCheckItem {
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ReviewCiItem {
    #[serde(rename_all = "camelCase")]
    VerifyHistory {
        timestamp: String,
        passed: bool,
        duration_secs: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tx_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coverage: Option<RunCoverage>,
    },
    #[serde(rename_all = "camelCase")]
    GithubCheck {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        conclusion: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        html_url: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCoordinated {
    pub track_id: String,
    pub spec_path: String,
}

/// CLI entry.
pub fn execute_review(
    range: String,
    json: bool,
    requirements: Vec<String>,
    id: Option<String>,
    timeout: Option<u64>,
    include_mentions: bool,
) -> Result<()> {
    let layout = crate::commands::helpers::get_layout().map_err(|e| {
        crate::commands::helpers::with_context_and_help("review: layout unavailable", &e)
    })?;
    let mut config = crate::config::load::load_config_or_default_warn(&layout);
    crate::impact::budget::apply_resolved_history_budget(&mut config, None);
    let work_dir = layout.root.as_std_path().to_path_buf();
    let opts = ReviewOpts {
        range,
        json,
        requirements,
        id,
        timeout,
        include_mentions,
        cancel: None,
        overall_deadline_override: None,
    };
    let mut out = std::io::stdout();
    execute_review_in(&layout, &work_dir, &config, &opts, &mut out)
}

/// Testable seam. Never writes `latest-impact.json`.
pub fn execute_review_in(
    layout: &Layout,
    work_dir: &Path,
    config: &Config,
    opts: &ReviewOpts,
    out: &mut impl Write,
) -> Result<()> {
    let review_cfg = &config.review;
    let backend_configured = github_backend_on(review_cfg) || conductor_backend_on(review_cfg);
    if opts.id.is_some() && !backend_configured {
        return Err(miette::miette!("--id requires a configured review backend"));
    }

    let cancel = match &opts.cancel {
        Some(flag) => Arc::clone(flag),
        None => crate::impact::budget::install_cancel_flag(),
    };
    let overall_secs = resolve_review_budget_secs(opts.timeout, config.review.overall_budget_secs);
    let deadline = if let Some(over) = opts.overall_deadline_override {
        Some(over)
    } else if overall_secs == 0 {
        None
    } else {
        Some(Instant::now() + Duration::from_secs(overall_secs))
    };
    let budget_secs = (overall_secs > 0).then_some(overall_secs);
    let mut completeness: Option<AnalysisCompleteness> = None;

    let (base_ref, head_ref, git_range) = parse_review_range(&opts.range)?;

    let raw_changes = files_changed_between(work_dir, &git_range, &base_ref)?;
    let files_total = raw_changes.len();
    let filtered = crate::git::ignore::filter_ignored_changes(
        raw_changes,
        &config.watch.ignore_patterns,
        true,
    )?;
    let mut files_changed = file_changes_to_review(&filtered);
    files_changed.sort_by(|a, b| a.path.cmp(&b.path));
    files_changed.dedup_by(|a, b| a.path == b.path && a.change_type == b.change_type);
    let files_changed_truncated = files_changed.len() > MAX_FILES_CHANGED;
    if files_changed_truncated {
        files_changed.truncate(MAX_FILES_CHANGED);
    }

    completeness = merge_completeness(
        completeness,
        overall_stage_stop(deadline, &cancel, budget_secs, "git"),
    );

    let (requirements_files_truncated, promised) =
        load_promised_requirements(layout, work_dir, review_cfg, opts)?;

    let classify = !review_cfg.expected_path_globs.is_empty()
        || promised.items.iter().any(|i| i.source != "conductor");
    let (files_intended, files_unexpected, files_intended_truncated, files_unexpected_truncated) =
        if classify {
            classify_paths(&files_changed, review_cfg, &promised.items)
        } else {
            (None, None, false, false)
        };

    completeness = merge_completeness(
        completeness,
        overall_stage_stop(deadline, &cancel, budget_secs, "storage"),
    );

    let snapshot = build_range_snapshot(work_dir, filtered, &head_ref);
    let skip_compose = completeness_is_overall(&completeness);
    let storage = if skip_compose {
        None
    } else {
        open_review_storage(layout)
    };

    let (blast, affected_symbols, tests, contracts, impact_c) = match &storage {
        Some(storage) => compose_impact(
            layout,
            work_dir,
            config,
            storage,
            &snapshot,
            ComposeParams {
                files_total,
                files_changed_truncated,
                cancel: Arc::clone(&cancel),
                overall_deadline: deadline,
                overall_budget_secs: budget_secs,
                base_ref: base_ref.clone(),
                head_ref: head_ref.clone(),
            },
        ),
        None => (
            ReviewBlast {
                status: "unavailable".to_string(),
                files_scanned: snapshot.changes.len(),
                files_total,
                files_capped: files_changed_truncated,
                nodes: 0,
                edges: 0,
                reason: Some(
                    completeness
                        .as_ref()
                        .filter(|c| c.scope == Some(CompletenessScope::Overall))
                        .map(blast_reason_for)
                        .unwrap_or_else(|| "ledger.db unavailable".to_string()),
                ),
                honesty_notes: Vec::new(),
            },
            Vec::new(),
            ReviewTests {
                status: "unavailable".to_string(),
                exercising: Vec::new(),
                untested: Vec::new(),
                notes: Some(
                    completeness
                        .as_ref()
                        .filter(|c| c.scope == Some(CompletenessScope::Overall))
                        .map(blast_reason_for)
                        .unwrap_or_else(|| "ledger.db unavailable".to_string()),
                ),
            },
            ReviewContracts {
                status: "unavailable".to_string(),
                items: Vec::new(),
                truncated: false,
            },
            None,
        ),
    };
    completeness = merge_completeness(completeness, impact_c);

    completeness = merge_completeness(
        completeness,
        overall_stage_stop(deadline, &cancel, budget_secs, "ledger_search"),
    );
    let overlap = match &storage {
        Some(storage) if !files_changed.is_empty() && !completeness_is_overall(&completeness) => {
            search_ledger_overlap(storage, &files_changed, opts.include_mentions)
        }
        _ => OverlapResult::skipped(),
    };

    let mut promised_out = promised;
    let (mut findings, coordinated) = load_conductor(review_cfg, opts.id.as_deref());
    if let Some(items) = conductor_requirement_items(review_cfg, opts.id.as_deref()) {
        merge_promised(&mut promised_out, items);
    }

    let suppress_github_policy = suppress_github_http(coordinated.is_some(), &findings.status);
    let would_fetch_github =
        github_backend_on(review_cfg) && opts.id.is_some() && !suppress_github_policy;
    let github_deadline_skip = would_fetch_github && github_helpers_should_skip(deadline, &cancel);
    if github_deadline_skip {
        completeness = merge_completeness(
            completeness,
            Some(completeness_for_overall(
                github_skip_stop(deadline, &cancel),
                budget_secs,
                "github",
            )),
        );
    }

    let suppress_github = suppress_github_policy || github_deadline_skip;
    let github_bits = if suppress_github {
        GithubBits {
            attempted: false,
            requirements: None,
            findings: Vec::new(),
        }
    } else {
        load_github(work_dir, review_cfg, opts.id.as_deref(), deadline, &cancel)
    };
    if let Some(items) = github_bits.requirements {
        merge_promised(&mut promised_out, items);
    }
    if github_bits.attempted {
        let conductor_produced = findings.status == "ok";
        let github_failed = github_bits
            .findings
            .iter()
            .any(|i| i.severity.as_deref() == Some("unavailable"));
        merge_findings(&mut findings, github_bits.findings);
        if conductor_produced || !github_failed {
            findings.status = "ok".to_string();
        } else {
            findings.status = "unavailable".to_string();
        }
    }

    let ci_evidence = load_ci_evidence(
        layout,
        review_cfg,
        work_dir,
        opts.id.as_deref(),
        suppress_github,
        snapshot.head_hash.as_deref(),
        files_changed.len(),
        DeadlineCancel {
            deadline,
            cancel: &cancel,
        },
    );

    let envelope = ReviewEnvelope {
        schema_version: REVIEW_SCHEMA_VERSION,
        kind: REVIEW_KIND.to_string(),
        analysis_mode: REVIEW_ANALYSIS_MODE.to_string(),
        range: git_range,
        base_ref,
        head_ref,
        files_changed,
        files_changed_truncated,
        blast,
        affected_symbols,
        tests,
        contracts,
        promised_requirements: promised_out,
        requirements_files_truncated,
        files_intended,
        files_unexpected,
        files_intended_truncated,
        files_unexpected_truncated,
        prior_decisions: overlap.items.clone(),
        prior_decisions_truncated: overlap.truncated,
        prior_decisions_rank: overlap.rank.clone(),
        prior_decisions_omitted: overlap.omitted,
        prior_decisions_partial: overlap.partial,
        prior_decisions_mentions_omitted: overlap.mentions_omitted,
        implementation_claims: overlap.items,
        implementation_claims_truncated: overlap.truncated,
        implementation_claims_rank: overlap.rank,
        implementation_claims_omitted: overlap.omitted,
        implementation_claims_partial: overlap.partial,
        implementation_claims_mentions_omitted: overlap.mentions_omitted,
        unresolved_findings: findings,
        ci_evidence,
        coordinated,
        completeness,
    };

    emit_review(&envelope, opts.json, out)
}

fn parse_review_range(range: &str) -> Result<(String, String, String)> {
    parse_pr_range(range).map_err(|e| {
        let msg = format!("{e}").replace("--pr range", "<RANGE>");
        miette::miette!("{msg}")
    })
}

fn github_backend_on(cfg: &ReviewConfig) -> bool {
    cfg.github.enabled
}

fn conductor_backend_on(cfg: &ReviewConfig) -> bool {
    !cfg.conductor.root.trim().is_empty()
}

fn file_changes_to_review(changes: &[FileChange]) -> Vec<ReviewFileChange> {
    changes
        .iter()
        .map(|c| {
            let path = normalize_path(&c.path);
            match &c.change_type {
                ChangeType::Added => ReviewFileChange {
                    path,
                    change_type: "added".to_string(),
                    old_path: None,
                },
                ChangeType::Modified => ReviewFileChange {
                    path,
                    change_type: "modified".to_string(),
                    old_path: None,
                },
                ChangeType::Deleted => ReviewFileChange {
                    path,
                    change_type: "deleted".to_string(),
                    old_path: None,
                },
                ChangeType::Renamed { old_path } => ReviewFileChange {
                    path,
                    change_type: "renamed".to_string(),
                    old_path: Some(normalize_path(old_path)),
                },
            }
        })
        .collect()
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn build_range_snapshot(work_dir: &Path, changes: Vec<FileChange>, head_ref: &str) -> RepoSnapshot {
    let (head_hash, branch_name) = match open_repo(work_dir) {
        Ok(repo) => get_head_info(&repo).unwrap_or_default(),
        Err(_) => (None, None),
    };
    let head_hash = resolve_commit_oid(work_dir, head_ref).ok().or(head_hash);
    RepoSnapshot {
        head_hash,
        branch_name,
        is_clean: changes.is_empty(),
        changes,
    }
}

fn open_review_storage(layout: &Layout) -> Option<StorageManager> {
    let db_path = layout.state_subdir().join("ledger.db");
    if !db_path.exists() {
        return None;
    }
    StorageManager::open_read_only_sqlite_only(layout).ok()
}

struct ComposeParams {
    files_total: usize,
    files_changed_truncated: bool,
    cancel: Arc<AtomicBool>,
    overall_deadline: Option<Instant>,
    overall_budget_secs: Option<u64>,
    base_ref: String,
    head_ref: String,
}

/// Merge base and head of the range, as commit ids. `None` when either cannot be
/// found; the run then claims nothing about how a symbol changed.
fn range_commits(work_dir: &Path, base_ref: &str, head_ref: &str) -> Option<(String, String)> {
    let repo = open_repo(work_dir).ok()?;
    let base = resolve_commit_oid(work_dir, base_ref).ok()?;
    let head = resolve_commit_oid(work_dir, head_ref).ok()?;
    let merge_base = merge_base_of(&repo, &base, &head)?;
    Some((merge_base, head))
}

fn compose_impact(
    layout: &Layout,
    work_dir: &Path,
    config: &Config,
    storage: &StorageManager,
    snapshot: &RepoSnapshot,
    params: ComposeParams,
) -> (
    ReviewBlast,
    Vec<String>,
    ReviewTests,
    ReviewContracts,
    Option<AnalysisCompleteness>,
) {
    let files_scanned = snapshot.changes.len();
    let files_total = params.files_total;
    let files_changed_truncated = params.files_changed_truncated;
    let cancel = Arc::clone(&params.cancel);
    let (base_commit, head_commit) =
        range_commits(work_dir, &params.base_ref, &params.head_ref).unzip();
    let impact = crate::commands::impact::compute_impact_from_snapshot_in_memory_with_history(
        storage,
        config,
        work_dir,
        snapshot.clone(),
        false,
        REVIEW_ANALYSIS_MODE,
        Vec::new(),
        crate::impact::orchestrator::ImpactHistoryOpts {
            skip_git_history_enrichment: false,
            cancel,
            overall_budget_secs: params.overall_budget_secs,
            overall_deadline: params.overall_deadline,
            base_commit,
            head_commit,
        },
    );
    let mut flows = AffectedFlowsReport::unavailable();
    let (blast, symbols, completeness) = match impact {
        Ok(packet) => {
            // The flows of this packet have the callers; none attached is unknown.
            if let Some(found) = packet.affected_flows.clone() {
                flows = mark_unread_range(storage.get_connection(), work_dir, &packet, found);
            } else if packet.changes.is_empty() {
                flows = compute_pr_affected_flows_soft(
                    Some(storage.get_connection()),
                    &packet.changes,
                    None,
                    &AffectedFlowsOpts::default(),
                );
            }
            let (blast, symbols) = review_blast_from_packet(
                &packet,
                files_scanned,
                files_total,
                files_changed_truncated,
            );
            (blast, symbols, packet.completeness)
        }
        Err(e) => (
            review_blast_compose_failed(files_scanned, files_total, files_changed_truncated, &e),
            Vec::new(),
            None,
        ),
    };

    let (tests, contracts) = match completeness.as_ref().filter(|c| is_overall_stop(c)) {
        Some(c) => (
            ReviewTests {
                status: "unavailable".to_string(),
                exercising: Vec::new(),
                untested: Vec::new(),
                notes: Some(blast_reason_for(c)),
            },
            ReviewContracts {
                status: "unavailable".to_string(),
                items: Vec::new(),
                truncated: false,
            },
        ),
        None => {
            let gaps = compute_pr_scan_test_gaps(layout, snapshot);
            (tests_from_gaps(&gaps), contracts_from_flows(&flows))
        }
    };
    (blast, symbols, tests, contracts, completeness)
}

fn review_blast_from_packet(
    packet: &crate::impact::packet::ImpactPacket,
    files_scanned: usize,
    files_total: usize,
    files_capped: bool,
) -> (ReviewBlast, Vec<String>) {
    let blast_radius = packet.blast_radius.as_ref();
    let edges = blast_radius.map(|b| b.edges.len()).unwrap_or(0);
    let nodes = blast_radius
        .map(|b| b.must_touch_files.len() + b.must_touch_symbols.len())
        .unwrap_or(0);
    let mut symbols = affected_symbols(packet);
    symbols.truncate(MAX_AFFECTED_SYMBOLS);
    let reason = packet.completeness.as_ref().map(blast_reason_for);
    let mut honesty_notes = blast_radius
        .map(|b| b.honesty_notes.clone())
        .unwrap_or_default();
    // The review has no list of risk reasons, and must still say that a changed
    // file was not read.
    honesty_notes.extend(
        packet
            .risk_reasons
            .iter()
            .filter(|reason| crate::impact::analysis::unread::is_unread_reason(reason))
            .cloned(),
    );
    honesty_notes.extend(packet.change_basis.call_graph_warning());
    (
        ReviewBlast {
            status: "ok".to_string(),
            files_scanned,
            files_total,
            files_capped,
            nodes,
            edges,
            reason,
            honesty_notes,
        },
        symbols,
    )
}

fn review_blast_compose_failed(
    files_scanned: usize,
    files_total: usize,
    files_capped: bool,
    err: &impl std::fmt::Display,
) -> ReviewBlast {
    ReviewBlast {
        status: "unavailable".to_string(),
        files_scanned,
        files_total,
        files_capped,
        nodes: 0,
        edges: 0,
        reason: Some(format!("impact compose failed: {err}")),
        honesty_notes: Vec::new(),
    }
}

fn blast_reason_for(c: &AnalysisCompleteness) -> String {
    let stop = match c.stop {
        CompletenessStop::Budget => "budget",
        CompletenessStop::Cancelled => "cancelled",
        CompletenessStop::Error => "error",
    };
    if c.scope == Some(CompletenessScope::Overall) {
        format!("overall analysis stopped ({stop})")
    } else {
        format!("history walk stopped ({stop})")
    }
}

fn overall_stage_stop(
    deadline: Option<Instant>,
    cancel: &AtomicBool,
    budget_secs: Option<u64>,
    stage: &str,
) -> Option<AnalysisCompleteness> {
    poll_overall_stop(deadline, cancel)
        .map(|stop| completeness_for_overall(stop, budget_secs, stage))
}

fn merge_completeness(
    existing: Option<AnalysisCompleteness>,
    incoming: Option<AnalysisCompleteness>,
) -> Option<AnalysisCompleteness> {
    match incoming {
        None => existing,
        Some(new) => match existing {
            Some(old) if old.scope == Some(CompletenessScope::Overall) => Some(old),
            _ => Some(new),
        },
    }
}

fn completeness_is_overall(c: &Option<AnalysisCompleteness>) -> bool {
    c.as_ref().is_some_and(is_overall_stop)
}

/// `request_count` is the ureq calls for one helper (PR+comments or PR+checks = 2).
pub(crate) fn should_skip_github_for_deadline(
    remaining: Option<Duration>,
    request_count: u32,
) -> bool {
    let Some(remaining) = remaining else {
        return false;
    };
    let budget = Duration::from_secs(8).saturating_mul(request_count);
    remaining < budget
}

fn remaining_until(deadline: Option<Instant>) -> Option<Duration> {
    deadline.map(|d| d.saturating_duration_since(Instant::now()))
}

fn github_helpers_should_skip(deadline: Option<Instant>, cancel: &AtomicBool) -> bool {
    poll_overall_stop(deadline, cancel).is_some()
        || should_skip_github_for_deadline(remaining_until(deadline), 2)
}

fn github_skip_stop(deadline: Option<Instant>, cancel: &AtomicBool) -> CompletenessStop {
    poll_overall_stop(deadline, cancel).unwrap_or(CompletenessStop::Budget)
}

struct DeadlineCancel<'a> {
    deadline: Option<Instant>,
    cancel: &'a AtomicBool,
}

fn tests_from_gaps(gaps: &TestGapsReport) -> ReviewTests {
    let mut exercising: Vec<String> = gaps
        .mapped_sample
        .iter()
        .map(|m| {
            if m.file.is_empty() {
                m.symbol.clone()
            } else {
                m.file.replace('\\', "/")
            }
        })
        .collect();
    exercising.sort();
    exercising.dedup();
    let mut untested: Vec<String> = gaps
        .unmapped
        .iter()
        .map(|u| {
            if u.file.is_empty() {
                u.symbol.clone()
            } else {
                u.file.replace('\\', "/")
            }
        })
        .collect();
    untested.sort();
    untested.dedup();
    let notes = if gaps.notes.is_empty() {
        None
    } else {
        Some(gaps.notes.join("; "))
    };
    ReviewTests {
        status: gaps.status.as_str().to_string(),
        exercising,
        untested,
        notes,
    }
}

fn contracts_from_flows(flows: &AffectedFlowsReport) -> ReviewContracts {
    let mut items: Vec<serde_json::Value> = flows
        .flows
        .iter()
        .filter_map(|f| serde_json::to_value(f).ok())
        .collect();
    items.sort_by_key(|a| a.to_string());
    let truncated = items.len() > MAX_CONTRACTS;
    items.truncate(MAX_CONTRACTS);
    ReviewContracts {
        status: flows.status.as_str().to_string(),
        items,
        truncated,
    }
}

fn path_stem(path: &str) -> Option<String> {
    let name = Path::new(path).file_stem()?.to_string_lossy();
    let stem = name.trim();
    if stem.is_empty() {
        None
    } else {
        Some(stem.to_string())
    }
}

struct OverlapResult {
    items: Vec<ReviewDecision>,
    truncated: bool,
    rank: Option<String>,
    omitted: Option<u32>,
    partial: bool,
    mentions_omitted: Option<u32>,
}

impl OverlapResult {
    fn skipped() -> Self {
        Self {
            items: Vec::new(),
            truncated: false,
            rank: None,
            omitted: None,
            partial: false,
            mentions_omitted: None,
        }
    }
}

struct OverlapAccum {
    tx_id: String,
    summary: String,
    category: String,
    committed_at: String,
    paths: BTreeSet<String>,
}

impl OverlapAccum {
    fn from_entry(entry: &crate::ledger::types::LedgerEntry) -> Self {
        Self {
            tx_id: entry.tx_id.clone(),
            summary: entry.summary.clone(),
            category: entry.category.to_string(),
            committed_at: entry.committed_at.clone(),
            paths: BTreeSet::new(),
        }
    }

    fn substantive_count(&self) -> usize {
        self.paths
            .iter()
            .filter(|path| substantive_review_key(path))
            .count()
    }

    fn to_decision(&self, mention_only: bool) -> ReviewDecision {
        ReviewDecision {
            tx_id: self.tx_id.clone(),
            summary: decision_summary(&self.summary),
            category: self.category.clone(),
            committed_at: self.committed_at.clone(),
            overlapping_paths: if mention_only {
                Vec::new()
            } else {
                self.paths.iter().cloned().collect()
            },
            mention_only,
        }
    }
}

fn search_ledger_overlap(
    storage: &StorageManager,
    files: &[ReviewFileChange],
    include_mentions: bool,
) -> OverlapResult {
    let db = LedgerDb::new(storage.get_connection());
    let keys = review_overlap_keys(files);
    let mut partial = false;
    let mut hits: BTreeMap<String, OverlapAccum> = BTreeMap::new();

    for key in &keys {
        let mut params = vec![key.clone()];
        if !key.starts_with("./") {
            params.push(format!("./{key}"));
        }
        for param in &params {
            match db.find_ledger_entries_by_changed_file(param) {
                Ok(entries) => {
                    for entry in entries {
                        record_overlap_hit(&mut hits, &entry, key);
                    }
                }
                Err(_) => partial = true,
            }
        }
        for param in &params {
            match db.find_ledger_entries_by_exact_entity_path(param) {
                Ok(entries) => {
                    for entry in entries {
                        record_overlap_hit(&mut hits, &entry, key);
                    }
                }
                Err(_) => partial = true,
            }
        }
    }

    let path_ids: BTreeSet<String> = hits.keys().cloned().collect();
    let mut path_rows: Vec<OverlapAccum> = hits.into_values().collect();
    path_rows.sort_by(path_rank_cmp);

    let mention_rows = if include_mentions {
        mention_hits(&db, files, &path_ids, &mut partial)
    } else {
        Vec::new()
    };

    let cap = MAX_PRIOR_DECISIONS.min(MAX_CLAIMS);
    let path_omitted = path_rows.len().saturating_sub(cap);
    let kept_paths: Vec<OverlapAccum> = path_rows.into_iter().take(cap).collect();
    let room = cap.saturating_sub(kept_paths.len());
    let mention_omitted = mention_rows.len().saturating_sub(room);
    let mut items: Vec<ReviewDecision> = kept_paths
        .iter()
        .map(|hit| hit.to_decision(false))
        .collect();
    items.extend(
        mention_rows
            .iter()
            .take(room)
            .map(|hit| hit.to_decision(true)),
    );

    OverlapResult {
        items,
        truncated: path_omitted > 0 || mention_omitted > 0,
        rank: Some(PRIOR_DECISIONS_RANK.to_string()),
        omitted: omit_count(path_omitted),
        partial,
        mentions_omitted: omit_count(mention_omitted),
    }
}

fn review_overlap_keys(files: &[ReviewFileChange]) -> Vec<String> {
    let mut keys = BTreeSet::new();
    for file in files {
        let path = crate::impact::path_class::normalize_path(&file.path);
        if !path.is_empty() {
            keys.insert(path);
        }
        if let Some(old) = &file.old_path {
            let old = crate::impact::path_class::normalize_path(old);
            if !old.is_empty() {
                keys.insert(old);
            }
        }
    }
    keys.into_iter().collect()
}

fn record_overlap_hit(
    hits: &mut BTreeMap<String, OverlapAccum>,
    entry: &crate::ledger::types::LedgerEntry,
    key: &str,
) {
    hits.entry(entry.tx_id.clone())
        .or_insert_with(|| OverlapAccum::from_entry(entry))
        .paths
        .insert(key.to_string());
}

fn substantive_review_key(key: &str) -> bool {
    let base = key.rsplit('/').next().unwrap_or(key);
    if base.eq_ignore_ascii_case("CHANGELOG.md") {
        return false;
    }
    !matches!(
        crate::impact::path_class::classify_path(key),
        crate::impact::path_class::PathClass::Governance
    )
}

fn path_rank_cmp(a: &OverlapAccum, b: &OverlapAccum) -> std::cmp::Ordering {
    b.substantive_count()
        .cmp(&a.substantive_count())
        .then(b.paths.len().cmp(&a.paths.len()))
        .then_with(|| committed_at_desc(&a.committed_at, &b.committed_at))
        .then_with(|| b.tx_id.cmp(&a.tx_id))
}

fn committed_at_desc(a: &str, b: &str) -> std::cmp::Ordering {
    let left = chrono::DateTime::parse_from_rfc3339(a).ok();
    let right = chrono::DateTime::parse_from_rfc3339(b).ok();
    match (left, right) {
        (Some(a_time), Some(b_time)) => b_time.cmp(&a_time),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

fn mention_hits(
    db: &LedgerDb<'_>,
    files: &[ReviewFileChange],
    path_ids: &BTreeSet<String>,
    partial: &mut bool,
) -> Vec<OverlapAccum> {
    // Path stems fill the cap. An old-path stem is searched only in a slot
    // those path stems left open, so it cannot evict a current stem.
    let mut path_stems: Vec<String> = files
        .iter()
        .filter_map(|file| path_stem(&file.path))
        .collect();
    path_stems.sort();
    path_stems.dedup();
    let mut old_stems: Vec<String> = files
        .iter()
        .filter_map(|file| file.old_path.as_deref().and_then(path_stem))
        .collect();
    old_stems.sort();
    old_stems.dedup();
    old_stems.retain(|stem| !path_stems.contains(stem));
    path_stems.truncate(MAX_SEARCH_STEMS);
    let room = MAX_SEARCH_STEMS.saturating_sub(path_stems.len());
    old_stems.truncate(room);
    path_stems.extend(old_stems);
    let stems = path_stems;
    let mut found: BTreeMap<String, OverlapAccum> = BTreeMap::new();
    for stem in &stems {
        match db.search_ledger(stem, None, None, false, Some(20), 0, false) {
            Ok(entries) => {
                for entry in entries {
                    if path_ids.contains(&entry.tx_id) {
                        continue;
                    }
                    found
                        .entry(entry.tx_id.clone())
                        .or_insert_with(|| OverlapAccum::from_entry(&entry));
                }
            }
            Err(_) => *partial = true,
        }
    }
    let mut rows: Vec<OverlapAccum> = found.into_values().collect();
    rows.sort_by(|a, b| {
        committed_at_desc(&a.committed_at, &b.committed_at).then_with(|| b.tx_id.cmp(&a.tx_id))
    });
    rows
}

fn decision_summary(summary: &str) -> String {
    let line = summary.lines().next().unwrap_or("").trim();
    let mut chars = line.chars();
    let head: String = chars.by_ref().take(200).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn omit_count(n: usize) -> Option<u32> {
    if n == 0 {
        None
    } else {
        Some(u32::try_from(n).unwrap_or(u32::MAX))
    }
}

fn load_promised_requirements(
    layout: &Layout,
    work_dir: &Path,
    cfg: &ReviewConfig,
    opts: &ReviewOpts,
) -> Result<(bool, ReviewRequirements)> {
    let mut paths: Vec<String> = Vec::new();
    paths.extend(cfg.requirements_files.iter().cloned());
    let mut cli = opts.requirements.clone();
    let requirements_files_truncated = cli.len() > MAX_REQUIREMENTS_PATHS;
    if requirements_files_truncated {
        cli.truncate(MAX_REQUIREMENTS_PATHS);
    }
    paths.extend(cli);
    paths.sort();
    paths.dedup();

    let mut items = Vec::new();
    for raw in paths {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let path = resolve_maybe_relative(work_dir, layout, raw);
        if !path.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let clipped = truncate_bytes(text.trim(), MAX_REQUIREMENT_TEXT);
        if clipped.is_empty() {
            continue;
        }
        items.push(ReviewRequirementItem {
            id: None,
            source: normalize_path(&path),
            text: clipped,
        });
    }
    items.sort_by(|a, b| a.source.cmp(&b.source));
    let truncated = items.len() > MAX_REQUIREMENT_ITEMS;
    items.truncate(MAX_REQUIREMENT_ITEMS);
    let status = if items.is_empty() { "none" } else { "ok" };
    Ok((
        requirements_files_truncated,
        ReviewRequirements {
            status: status.to_string(),
            items,
            truncated,
        },
    ))
}

fn resolve_maybe_relative(work_dir: &Path, layout: &Layout, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else if work_dir.join(&p).exists() {
        work_dir.join(p)
    } else {
        layout.root.as_std_path().join(p)
    }
}

fn truncate_bytes(text: &str, max: usize) -> String {
    let mut bytes = text.as_bytes();
    if bytes.len() <= max {
        return text.to_string();
    }
    bytes = &bytes[..max];
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(e) => {
            let valid = e.valid_up_to();
            String::from_utf8_lossy(&bytes[..valid]).into_owned()
        }
    }
}

fn classify_paths(
    files: &[ReviewFileChange],
    cfg: &ReviewConfig,
    reqs: &[ReviewRequirementItem],
) -> (Option<Vec<String>>, Option<Vec<String>>, bool, bool) {
    let set = compile_globs(&cfg.expected_path_globs);
    let req_blob: String = reqs
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut intended = Vec::new();
    let mut unexpected = Vec::new();
    for f in files {
        let glob_hit = set.as_ref().map(|g| g.is_match(&f.path)).unwrap_or(false);
        let req_hit = !req_blob.is_empty() && req_blob.contains(&f.path);
        if glob_hit || req_hit {
            intended.push(f.path.clone());
        } else {
            unexpected.push(f.path.clone());
        }
    }
    intended.sort();
    intended.dedup();
    unexpected.sort();
    unexpected.dedup();
    let intended_truncated = intended.len() > MAX_FILES_CLASSIFIED;
    let unexpected_truncated = unexpected.len() > MAX_FILES_CLASSIFIED;
    intended.truncate(MAX_FILES_CLASSIFIED);
    unexpected.truncate(MAX_FILES_CLASSIFIED);
    (
        Some(intended),
        Some(unexpected),
        intended_truncated,
        unexpected_truncated,
    )
}

fn compile_globs(patterns: &[String]) -> Option<GlobSet> {
    if patterns.is_empty() {
        return None;
    }
    let mut builder = GlobSetBuilder::new();
    let mut any = false;
    for p in patterns {
        if let Ok(g) = Glob::new(p) {
            builder.add(g);
            any = true;
        }
    }
    if !any {
        return None;
    }
    builder.build().ok()
}

fn merge_promised(dest: &mut ReviewRequirements, extra: Vec<ReviewRequirementItem>) {
    dest.items.extend(extra);
    dest.items
        .sort_by(|a, b| a.source.cmp(&b.source).then(a.text.cmp(&b.text)));
    dest.items.dedup();
    dest.truncated = dest.items.len() > MAX_REQUIREMENT_ITEMS;
    dest.items.truncate(MAX_REQUIREMENT_ITEMS);
    if !dest.items.is_empty() {
        dest.status = "ok".to_string();
    }
}

fn merge_findings(dest: &mut ReviewFindings, extra: Vec<ReviewFindingItem>) {
    dest.items.extend(extra);
    dest.items
        .sort_by(|a, b| a.source.cmp(&b.source).then(a.title.cmp(&b.title)));
    dest.truncated = dest.items.len() > MAX_FINDINGS;
    dest.items.truncate(MAX_FINDINGS);
    if !dest.items.is_empty() {
        dest.status = "ok".to_string();
    }
}

fn load_conductor(
    cfg: &ReviewConfig,
    id: Option<&str>,
) -> (ReviewFindings, Option<ReviewCoordinated>) {
    if !conductor_backend_on(cfg) {
        return (
            ReviewFindings {
                status: "none".to_string(),
                items: Vec::new(),
                truncated: false,
            },
            None,
        );
    }
    let Some(id) = id else {
        return (
            ReviewFindings {
                status: "none".to_string(),
                items: Vec::new(),
                truncated: false,
            },
            None,
        );
    };
    match resolve_conductor_track(&cfg.conductor.root, id) {
        Ok((track_id, spec_path)) => {
            let findings = conductor_findings(spec_path.parent().unwrap_or(Path::new("")));
            (
                findings,
                Some(ReviewCoordinated {
                    track_id,
                    spec_path: normalize_path(&spec_path),
                }),
            )
        }
        Err(reason) => {
            let genuine_miss = reason.contains("no conductor track matching");
            if id.parse::<u64>().is_ok() && cfg.github.enabled && genuine_miss {
                (
                    ReviewFindings {
                        status: "none".to_string(),
                        items: Vec::new(),
                        truncated: false,
                    },
                    None,
                )
            } else {
                (
                    ReviewFindings {
                        status: "unavailable".to_string(),
                        items: vec![ReviewFindingItem {
                            source: "conductor".to_string(),
                            title: reason,
                            severity: Some("unavailable".to_string()),
                        }],
                        truncated: false,
                    },
                    None,
                )
            }
        }
    }
}

fn conductor_requirement_items(
    cfg: &ReviewConfig,
    id: Option<&str>,
) -> Option<Vec<ReviewRequirementItem>> {
    let id = id?;
    if !conductor_backend_on(cfg) {
        return None;
    }
    let (track_id, spec_path) = resolve_conductor_track(&cfg.conductor.root, id).ok()?;
    let text = std::fs::read_to_string(&spec_path).ok()?;
    let objective = extract_heading_section(&text, &["Objective"]);
    let dod = extract_heading_section(&text, &["Definition of Done"]);
    let mut items = Vec::new();
    if let Some(t) = objective {
        items.push(ReviewRequirementItem {
            id: Some(track_id.clone()),
            source: format!("{}#objective", normalize_path(&spec_path)),
            text: truncate_bytes(&t, MAX_REQUIREMENT_TEXT),
        });
    }
    if let Some(t) = dod {
        items.push(ReviewRequirementItem {
            id: Some(track_id),
            source: format!("{}#dod", normalize_path(&spec_path)),
            text: truncate_bytes(&t, MAX_REQUIREMENT_TEXT),
        });
    }
    if items.is_empty() { None } else { Some(items) }
}

fn resolve_conductor_track(root: &str, id: &str) -> std::result::Result<(String, PathBuf), String> {
    let root = PathBuf::from(root.trim());
    if !root.is_dir() {
        return Err("conductor root is not a directory".to_string());
    }
    let exact = root.join(id);
    if exact.is_dir() {
        let spec = exact.join("spec.md");
        if spec.is_file() {
            return Ok((id.to_string(), spec));
        }
    }
    let prefix = format!("{id}-");
    let mut matches = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&root) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name == id || name.starts_with(&prefix) {
                let spec = ent.path().join("spec.md");
                if spec.is_file() {
                    matches.push((name, spec));
                }
            }
        }
    }
    matches.sort_by(|a, b| a.0.cmp(&b.0));
    match matches.as_slice() {
        [(name, spec)] => Ok((name.clone(), spec.clone())),
        [] => Err(format!("no conductor track matching `{id}`")),
        _ => Err(format!("ambiguous conductor track prefix `{id}`")),
    }
}

fn is_named_heading(line: &str, names: &[&str]) -> bool {
    let t = line.trim();
    if !t.starts_with("##") {
        return false;
    }
    let rest = t.trim_start_matches('#').trim();
    let rest = if let Some((n, tail)) = rest.split_once('.') {
        if n.chars().all(|c| c.is_ascii_digit()) {
            tail.trim()
        } else {
            rest
        }
    } else {
        rest
    };
    names.iter().any(|n| rest.eq_ignore_ascii_case(n))
}

fn extract_heading_section(markdown: &str, names: &[&str]) -> Option<String> {
    let mut lines = markdown.lines();
    let mut collecting = false;
    let mut buf = Vec::new();
    for line in lines.by_ref() {
        if is_named_heading(line, names) {
            collecting = true;
            continue;
        }
        if collecting && line.trim_start().starts_with("## ") {
            break;
        }
        if collecting {
            buf.push(line);
        }
    }
    let text = buf.join("\n").trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

fn conductor_findings(track_dir: &Path) -> ReviewFindings {
    let mut items = Vec::new();
    let Ok(rd) = std::fs::read_dir(track_dir) else {
        return ReviewFindings {
            status: "unavailable".to_string(),
            items: Vec::new(),
            truncated: false,
        };
    };
    let mut names: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            n == "review.md"
                || (n.ends_with("-review.md") && !n.eq_ignore_ascii_case("AI-review.md"))
        })
        .collect();
    names.sort();
    for path in names {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let source = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("review")
            .to_string();
        for line in text.lines() {
            let t = line.trim();
            if !t.starts_with('|') || !conductor_finding_row_is_open(t) {
                continue;
            }
            items.push(ReviewFindingItem {
                source: source.clone(),
                title: truncate_bytes(t, 256),
                severity: None,
            });
        }
    }
    items.sort_by(|a, b| a.title.cmp(&b.title));
    items.dedup();
    let truncated = items.len() > MAX_FINDINGS;
    items.truncate(MAX_FINDINGS);
    ReviewFindings {
        status: "ok".to_string(),
        items,
        truncated,
    }
}

const CONDUCTOR_CLOSED_CELLS: &[&str] = &[
    "closed",
    "folded",
    "declined",
    "verified_fixed",
    "agree — fold",
    "agree - fold",
    "resolved",
];

fn normalize_conductor_cell(c: &str) -> String {
    c.trim()
        .trim_matches(|ch| ch == '*' || ch == '`' || ch == '_')
        .to_ascii_lowercase()
}

fn conductor_finding_row_is_open(t: &str) -> bool {
    let cells: Vec<String> = t
        .split('|')
        .map(normalize_conductor_cell)
        .filter(|c| !c.is_empty())
        .collect();
    if cells
        .iter()
        .any(|c| CONDUCTOR_CLOSED_CELLS.contains(&c.as_str()))
    {
        return false;
    }
    t.contains("- [ ]") || t.contains("UNRESOLVED") || cells.iter().any(|c| c == "open")
}

fn should_fetch_github_checks(cfg: &ReviewConfig) -> bool {
    cfg.github.enabled && cfg.ci.github_checks
}

/// Skip GitHub findings *and* check-run HTTP when conductor already owns
/// the `--id` (resolved track) or reported a real failure (ambiguous /
/// slug miss). Genuine numeric miss stays `status: none` so GitHub may run.
fn suppress_github_http(coordinated: bool, findings_status: &str) -> bool {
    coordinated || findings_status == "unavailable"
}

struct GithubBits {
    attempted: bool,
    requirements: Option<Vec<ReviewRequirementItem>>,
    findings: Vec<ReviewFindingItem>,
}

fn load_github(
    work_dir: &Path,
    cfg: &ReviewConfig,
    id: Option<&str>,
    deadline: Option<Instant>,
    cancel: &AtomicBool,
) -> GithubBits {
    if github_helpers_should_skip(deadline, cancel) {
        return GithubBits {
            attempted: false,
            requirements: None,
            findings: Vec::new(),
        };
    }
    if !cfg.github.enabled {
        return GithubBits {
            attempted: false,
            requirements: None,
            findings: Vec::new(),
        };
    }
    let Some(id) = id else {
        return GithubBits {
            attempted: false,
            requirements: None,
            findings: Vec::new(),
        };
    };
    if id.parse::<u64>().is_err() {
        return GithubBits {
            attempted: false,
            requirements: None,
            findings: Vec::new(),
        };
    }
    let token = std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GH_TOKEN"))
        .ok();
    let Some(token) = token else {
        return GithubBits {
            attempted: true,
            requirements: None,
            findings: vec![ReviewFindingItem {
                source: "github".to_string(),
                title: "GITHUB_TOKEN / GH_TOKEN missing".to_string(),
                severity: Some("unavailable".to_string()),
            }],
        };
    };
    let repo = resolve_github_repo(work_dir, &cfg.github.repo);
    let Some(repo) = repo else {
        return GithubBits {
            attempted: true,
            requirements: None,
            findings: vec![ReviewFindingItem {
                source: "github".to_string(),
                title: "github repo unparseable (set [review.github].repo or origin)".to_string(),
                severity: Some("unavailable".to_string()),
            }],
        };
    };
    match fetch_github_pr(&token, &repo, id) {
        Ok(bits) => bits,
        Err(reason) => GithubBits {
            attempted: true,
            requirements: None,
            findings: vec![ReviewFindingItem {
                source: "github".to_string(),
                title: reason,
                severity: Some("unavailable".to_string()),
            }],
        },
    }
}

fn resolve_github_repo(work_dir: &Path, configured: &str) -> Option<String> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.trim_matches('/').to_string());
    }
    let output = crate::git::git_command()
        .ok()?
        .args(["remote", "get-url", "origin"])
        .current_dir(work_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&output.stdout);
    parse_origin_owner_repo(url.trim())
}

fn parse_origin_owner_repo(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches(".git");
    if let Some(rest) = url.strip_prefix("git@") {
        let (_, path) = rest.split_once(':')?;
        return owner_repo(path);
    }
    if let Some(idx) = url.find("github.com/") {
        return owner_repo(&url[idx + "github.com/".len()..]);
    }
    if let Some(idx) = url.find("github.com:") {
        return owner_repo(&url[idx + "github.com:".len()..]);
    }
    None
}

fn owner_repo(path: &str) -> Option<String> {
    let path = path.trim().trim_start_matches('/');
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn fetch_github_pr(token: &str, repo: &str, pr: &str) -> std::result::Result<GithubBits, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(8))
        .build();
    let url = format!("{GITHUB_API_BASE}/repos/{repo}/pulls/{pr}");
    let body = github_get_json(&agent, token, &url)?;
    let mut reqs = Vec::new();
    if let Some(text) = body.get("body").and_then(|v| v.as_str()) {
        let clipped = truncate_bytes(text.trim(), MAX_REQUIREMENT_TEXT);
        if !clipped.is_empty() {
            reqs.push(ReviewRequirementItem {
                id: Some(pr.to_string()),
                source: format!("github:{repo}#{pr}"),
                text: clipped,
            });
        }
    }
    let comments_url = format!("{GITHUB_API_BASE}/repos/{repo}/pulls/{pr}/comments");
    let mut findings = Vec::new();
    if let Ok(comments) = github_get_json(&agent, token, &comments_url)
        && let Some(arr) = comments.as_array()
    {
        for c in arr {
            let title = c
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                continue;
            }
            findings.push(ReviewFindingItem {
                source: "github".to_string(),
                title: truncate_bytes(&title, 256),
                severity: None,
            });
        }
    }
    findings.sort_by(|a, b| a.title.cmp(&b.title));
    findings.truncate(MAX_FINDINGS);
    Ok(GithubBits {
        attempted: true,
        requirements: if reqs.is_empty() { None } else { Some(reqs) },
        findings,
    })
}

fn github_get_json(
    agent: &ureq::Agent,
    token: &str,
    url: &str,
) -> std::result::Result<serde_json::Value, String> {
    let resp = agent
        .get(url)
        .set("Authorization", &format!("Bearer {token}"))
        .set("User-Agent", "ledgerful-review")
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", GITHUB_API_VERSION)
        .call()
        .map_err(|e| format!("github http: {e}"))?;
    resp.into_json().map_err(|e| format!("github json: {e}"))
}

#[allow(clippy::too_many_arguments)]
fn load_ci_evidence(
    layout: &Layout,
    cfg: &ReviewConfig,
    work_dir: &Path,
    id: Option<&str>,
    suppress_github: bool,
    bound_head: Option<&str>,
    files_changed_len: usize,
    clock: DeadlineCancel<'_>,
) -> ReviewCiEvidence {
    let bound_head = bound_head
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let bound = bound_head.as_deref();

    let mut items = Vec::new();
    let mut historical = Vec::new();
    let mut no_checks = Vec::new();
    let mut historical_no_checks = Vec::new();
    let history_path = layout.reports_dir().join(VERIFY_HISTORY);
    if history_path.exists() {
        match std::fs::read_to_string(&history_path) {
            Ok(content) => match parse_verify_history(&content) {
                Ok(recs) => {
                    for r in recs {
                        let VerifyHistoryRecord {
                            timestamp,
                            passed,
                            duration_secs,
                            tx_id,
                            head,
                            no_checks: stored_reason,
                            coverage,
                        } = r;
                        if passed && let Some(stored_reason) = stored_reason {
                            let item = ReviewCiNoCheckItem {
                                timestamp,
                                duration_secs,
                                tx_id,
                                head,
                                reason: crate::verify::no_checks::reason_label(&stored_reason)
                                    .to_string(),
                                coverage,
                            };
                            if verify_history_target_bound(item.head.as_deref(), bound) {
                                no_checks.push(item);
                            } else {
                                historical_no_checks.push(item);
                            }
                        } else {
                            let item = ReviewCiItem::VerifyHistory {
                                timestamp,
                                passed,
                                duration_secs,
                                tx_id,
                                head,
                                coverage,
                            };
                            if verify_history_target_bound(item_head(&item), bound) {
                                items.push(item);
                            } else {
                                historical.push(item);
                            }
                        }
                    }
                }
                Err(e) => {
                    return unavailable_ci(bound_head).with_note_unused(e);
                }
            },
            Err(_) => {
                return unavailable_ci(bound_head);
            }
        }
    }

    if !suppress_github
        && should_fetch_github_checks(cfg)
        && let Some((pr_sha, extra)) =
            fetch_github_checks(work_dir, cfg, id, clock.deadline, clock.cancel)
    {
        if github_checks_target_bound(&pr_sha, bound) {
            items.extend(extra);
        } else {
            historical.extend(extra);
        }
    }

    sort_ci_items(&mut items);
    sort_ci_items(&mut historical);
    sort_ci_no_check_items(&mut no_checks);
    sort_ci_no_check_items(&mut historical_no_checks);
    let truncated = items.len() > MAX_CI;
    items.truncate(MAX_CI);
    let historical_truncated = historical.len() > MAX_CI;
    historical.truncate(MAX_CI);
    let no_checks_truncated = no_checks.len() > MAX_CI;
    no_checks.truncate(MAX_CI);
    let historical_no_checks_truncated = historical_no_checks.len() > MAX_CI;
    historical_no_checks.truncate(MAX_CI);
    let status = if !items.is_empty() {
        "ok"
    } else if !no_checks.is_empty() || files_changed_len > 0 {
        "unverified"
    } else {
        "unavailable"
    };
    ReviewCiEvidence {
        status: status.to_string(),
        items,
        truncated,
        bound_head,
        historical,
        historical_truncated,
        no_checks,
        no_checks_truncated,
        historical_no_checks,
        historical_no_checks_truncated,
    }
}

fn unavailable_ci(bound_head: Option<String>) -> ReviewCiEvidence {
    ReviewCiEvidence {
        status: "unavailable".to_string(),
        bound_head,
        ..ReviewCiEvidence::default()
    }
}

impl ReviewCiEvidence {
    fn with_note_unused(mut self, _e: serde_json::Error) -> Self {
        self.status = "unavailable".to_string();
        self
    }
}

fn item_head(item: &ReviewCiItem) -> Option<&str> {
    match item {
        ReviewCiItem::VerifyHistory { head, .. } => head.as_deref(),
        ReviewCiItem::GithubCheck { .. } => None,
    }
}

fn verify_history_target_bound(head: Option<&str>, bound_head: Option<&str>) -> bool {
    match (head, bound_head) {
        (Some(head), Some(bound)) => {
            !head.is_empty() && !bound.is_empty() && head.eq_ignore_ascii_case(bound)
        }
        _ => false,
    }
}

pub(crate) fn github_checks_target_bound(pr_head_sha: &str, bound_head: Option<&str>) -> bool {
    bound_head.is_some_and(|bound| {
        !bound.is_empty() && !pr_head_sha.is_empty() && bound.eq_ignore_ascii_case(pr_head_sha)
    })
}

fn sort_ci_items(items: &mut [ReviewCiItem]) {
    items.sort_by(|a, b| ci_item_ord(a).cmp(&ci_item_ord(b)));
}

fn sort_ci_no_check_items(items: &mut [ReviewCiNoCheckItem]) {
    items.sort_by(|a, b| {
        (
            Reverse(a.timestamp.as_str()),
            a.tx_id.as_deref().unwrap_or(""),
        )
            .cmp(&(
                Reverse(b.timestamp.as_str()),
                b.tx_id.as_deref().unwrap_or(""),
            ))
    });
}

fn ci_item_ord(item: &ReviewCiItem) -> (u8, Reverse<&str>, &str) {
    match item {
        ReviewCiItem::VerifyHistory {
            timestamp, tx_id, ..
        } => (
            0,
            Reverse(timestamp.as_str()),
            tx_id.as_deref().unwrap_or(""),
        ),
        ReviewCiItem::GithubCheck { name, .. } => (1, Reverse(""), name.as_str()),
    }
}

fn fetch_github_checks(
    work_dir: &Path,
    cfg: &ReviewConfig,
    id: Option<&str>,
    deadline: Option<Instant>,
    cancel: &AtomicBool,
) -> Option<(String, Vec<ReviewCiItem>)> {
    if github_helpers_should_skip(deadline, cancel) {
        return None;
    }
    let token = std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GH_TOKEN"))
        .ok()?;
    let repo = resolve_github_repo(work_dir, &cfg.github.repo)?;
    let pr = id.filter(|s| s.parse::<u64>().is_ok())?;
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(8))
        .build();
    let url = format!("{GITHUB_API_BASE}/repos/{repo}/pulls/{pr}");
    let body = github_get_json(&agent, &token, &url).ok()?;
    let sha = body.get("head")?.get("sha")?.as_str()?.to_string();
    let checks_url = format!("{GITHUB_API_BASE}/repos/{repo}/commits/{sha}/check-runs");
    let json = github_get_json(&agent, &token, &checks_url).ok()?;
    let arr = json.get("check_runs")?.as_array()?;
    let mut items = Vec::new();
    for c in arr {
        let name = c.get("name")?.as_str()?.to_string();
        items.push(ReviewCiItem::GithubCheck {
            name,
            conclusion: c
                .get("conclusion")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            html_url: c
                .get("html_url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        });
    }
    Some((sha, items))
}

/// 0722: the saved runs of the reviewed commit, each with what it covered.
fn current_runs_line(ci: &ReviewCiEvidence) -> Option<String> {
    let mut runs: Vec<String> = ci
        .items
        .iter()
        .filter_map(|item| match item {
            ReviewCiItem::VerifyHistory {
                passed, coverage, ..
            } => Some(format!(
                "{}, {}",
                if *passed { "passed" } else { "failed" },
                coverage_label(coverage.as_ref())
            )),
            ReviewCiItem::GithubCheck { .. } => None,
        })
        .collect();
    runs.extend(
        ci.no_checks
            .iter()
            .map(|item| format!("no checks ran, {}", coverage_label(item.coverage.as_ref()))),
    );
    if runs.is_empty() {
        return None;
    }
    if ci.truncated || ci.no_checks_truncated {
        runs.push("more not shown".to_string());
    }
    Some(format!(
        "Saved verification of this commit: {}.",
        runs.join("; ")
    ))
}

fn emit_review(envelope: &ReviewEnvelope, json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        if envelope
            .completeness
            .as_ref()
            .is_some_and(|c| c.stop == CompletenessStop::Budget && is_overall_stop(c))
        {
            eprintln!("{REVIEW_BUDGET_WARN}");
        }
        let body = crate::output::json::format_json(envelope)?;
        write!(out, "{body}").map_err(|e| miette::miette!("review json write: {e}"))?;
        return Ok(());
    }
    writeln!(
        out,
        "review {} — {} file(s) changed.",
        envelope.range,
        envelope.files_changed.len()
    )
    .map_err(|e| miette::miette!("review write: {e}"))?;
    if let Some(c) = envelope
        .completeness
        .as_ref()
        .filter(|c| c.scope == Some(CompletenessScope::Overall))
    {
        let stage = c.stage.as_deref().unwrap_or("unknown");
        writeln!(out, "overall stop ({stage}).")
            .map_err(|e| miette::miette!("review write: {e}"))?;
    }
    for note in &envelope.blast.honesty_notes {
        writeln!(out, "{note}").map_err(|e| miette::miette!("review write: {e}"))?;
    }
    if let Some(line) = current_runs_line(&envelope.ci_evidence) {
        writeln!(out, "{line}").map_err(|e| miette::miette!("review write: {e}"))?;
    }
    writeln!(out, "Use --json for the agent envelope.")
        .map_err(|e| miette::miette!("review write: {e}"))?;
    Ok(())
}

#[allow(dead_code)]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::Cli;
    use camino::Utf8Path;
    use clap::{CommandFactory, Parser};
    use serde_json::json;
    use std::fs;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};
    use tempfile::tempdir;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    fn parse_cli(args: &[&str]) -> std::result::Result<Cli, clap::Error> {
        let mut full = vec!["ledgerful"];
        full.extend_from_slice(args);
        Cli::try_parse_from(full)
    }

    fn git(dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("git")
    }

    fn init_git_repo(dir: &Path) {
        assert!(git(dir, &["init", "-b", "main"]).status.success());
        git(dir, &["config", "user.email", "t@example.com"]);
        git(dir, &["config", "user.name", "t"]);
        fs::write(dir.join("README.md"), "one\n").unwrap();
        assert!(git(dir, &["add", "README.md"]).status.success());
        assert!(git(dir, &["commit", "-m", "first"]).status.success());
        fs::write(dir.join("README.md"), "two\n").unwrap();
        assert!(git(dir, &["add", "README.md"]).status.success());
        assert!(git(dir, &["commit", "-m", "second"]).status.success());
    }

    fn harness() -> (tempfile::TempDir, Layout, PathBuf, Config) {
        let tmp = tempdir().unwrap();
        init_git_repo(tmp.path());
        let work = tmp.path().to_path_buf();
        let root = Utf8Path::from_path(&work).expect("utf8");
        let state = root.join(".ledgerful");
        let layout = Layout::from_roots(root, &state);
        layout.ensure_state_dir().unwrap();
        (tmp, layout, work, Config::default())
    }

    fn harness_with_storage() -> (tempfile::TempDir, Layout, PathBuf, Config) {
        let (tmp, layout, work, config) = harness();
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path())
            .expect("ledger.db");
        (tmp, layout, work, config)
    }

    fn expired_deadline() -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now)
    }

    fn run(
        layout: &Layout,
        work: &Path,
        config: &Config,
        opts: ReviewOpts,
    ) -> (Result<()>, String) {
        let mut buf = Vec::new();
        let result = execute_review_in(layout, work, config, &opts, &mut buf);
        (result, String::from_utf8_lossy(&buf).into_owned())
    }

    fn parse_env(stdout: &str) -> ReviewEnvelope {
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("json: {e}\n{stdout}"))
    }

    #[test]
    fn review_help_lists_range_and_json() {
        let cmd = Cli::command();
        let review = cmd
            .get_subcommands()
            .find(|c| c.get_name() == "review")
            .expect("review subcommand");
        let help = review.clone().render_help().to_string();
        assert!(help.contains("RANGE"), "{help}");
        assert!(help.contains("--json"), "{help}");
        assert!(help.contains("--requirements"), "{help}");
        assert!(help.contains("--id"), "{help}");
        assert!(help.contains("--include-mentions"), "{help}");
        assert!(help.contains("Overall review emit budget"), "{help}");
        assert!(
            !help.contains("History-walk wall-clock"),
            "review --timeout is overall emit, not history-walk:\n{help}"
        );
        assert!(
            !review
                .get_arguments()
                .any(|a| a.get_long() == Some("track")),
            "review must not grow a --track flag:\n{help}"
        );
    }

    #[test]
    fn review_config_default__overall_budget_secs_is_25() {
        assert_eq!(Config::default().review.overall_budget_secs, 25);
        assert_eq!(
            Config::default().review.overall_budget_secs,
            crate::impact::budget::DEFAULT_REVIEW_BUDGET_SECS
        );
    }

    #[test]
    fn should_skip_github_for_deadline__remaining_below_two_request_budget__true() {
        assert!(!should_skip_github_for_deadline(None, 2));
        assert!(!should_skip_github_for_deadline(
            Some(Duration::from_secs(16)),
            2
        ));
        assert!(should_skip_github_for_deadline(
            Some(Duration::from_secs(15)),
            2
        ));
        assert!(should_skip_github_for_deadline(Some(Duration::ZERO), 2));
        assert!(!github_helpers_should_skip(
            Some(Instant::now() + Duration::from_secs(60)),
            &AtomicBool::new(false)
        ));
        assert!(github_helpers_should_skip(
            Some(expired_deadline()),
            &AtomicBool::new(false)
        ));
        assert!(github_helpers_should_skip(
            Some(Instant::now() + Duration::from_secs(60)),
            &AtomicBool::new(true)
        ));
    }

    #[test]
    fn review_pipeline__storage_gate_sets_stage_storage() {
        let c = overall_stage_stop(
            Some(expired_deadline()),
            &AtomicBool::new(false),
            Some(25),
            "storage",
        )
        .expect("stop");
        assert_eq!(c.scope, Some(CompletenessScope::Overall));
        assert_eq!(c.stage.as_deref(), Some("storage"));
        assert_eq!(c.stop, CompletenessStop::Budget);
    }

    #[test]
    fn review_pipeline__ledger_search_gate_sets_stage_ledger_search() {
        let c = overall_stage_stop(
            Some(expired_deadline()),
            &AtomicBool::new(false),
            Some(25),
            "ledger_search",
        )
        .expect("stop");
        assert_eq!(c.stage.as_deref(), Some("ledger_search"));
    }

    #[test]
    fn review_pipeline__overall_stage_stop_delegates_to_poll_overall_stop() {
        let idle = AtomicBool::new(false);
        let cancelled = AtomicBool::new(true);
        let future = Instant::now() + Duration::from_secs(60);
        assert!(overall_stage_stop(Some(future), &idle, Some(25), "git").is_none());
        let budget =
            overall_stage_stop(Some(expired_deadline()), &idle, Some(25), "git").expect("budget");
        assert_eq!(budget.stop, CompletenessStop::Budget);
        let cancel = overall_stage_stop(Some(future), &cancelled, Some(25), "git").expect("cancel");
        assert_eq!(cancel.stop, CompletenessStop::Cancelled);
        let cancel_over_budget =
            overall_stage_stop(Some(expired_deadline()), &cancelled, Some(25), "git")
                .expect("cancel-wins");
        assert_eq!(cancel_over_budget.stop, CompletenessStop::Cancelled);
    }

    #[test]
    fn review_pipeline__github_skip_cancel_wins_stage_github() {
        let cancelled = AtomicBool::new(true);
        let future = Instant::now() + Duration::from_secs(60);
        assert!(github_helpers_should_skip(Some(future), &cancelled));
        assert_eq!(
            github_skip_stop(Some(future), &cancelled),
            CompletenessStop::Cancelled
        );
        let idle = AtomicBool::new(false);
        assert_eq!(
            github_skip_stop(Some(expired_deadline()), &idle),
            CompletenessStop::Budget
        );
        let github = completeness_for_overall(
            github_skip_stop(Some(future), &cancelled),
            Some(25),
            "github",
        );
        assert_eq!(github.stage.as_deref(), Some("github"));
        assert_eq!(github.stop, CompletenessStop::Cancelled);
        let federated = completeness_for_overall(CompletenessStop::Budget, Some(25), "federated");
        let merged = merge_completeness(Some(federated), Some(github));
        assert_eq!(
            merged.as_ref().and_then(|c| c.stage.as_deref()),
            Some("federated")
        );
    }

    #[test]
    fn compose_impact__overall_stop_skips_test_gaps_and_affected_flows() {
        let (_tmp, layout, work, config) = harness_with_storage();
        let storage = StorageManager::open_read_only_sqlite_only(&layout).expect("ro");
        let (base_ref, head_ref, git_range) = parse_review_range("HEAD~1..HEAD").expect("range");
        let raw = files_changed_between(&work, &git_range, &base_ref).expect("diff");
        let snapshot = build_range_snapshot(&work, raw, &head_ref);
        let cancel = Arc::new(AtomicBool::new(false));
        let (_blast, _symbols, tests, contracts, completeness) = compose_impact(
            &layout,
            &work,
            &config,
            &storage,
            &snapshot,
            ComposeParams {
                files_total: snapshot.changes.len(),
                files_changed_truncated: false,
                cancel,
                overall_deadline: Some(expired_deadline()),
                overall_budget_secs: Some(25),
                base_ref,
                head_ref,
            },
        );
        assert!(
            completeness.as_ref().is_some_and(is_overall_stop),
            "compose must stop overall: {completeness:?}"
        );
        assert_eq!(tests.status, "unavailable");
        assert!(
            tests.exercising.is_empty(),
            "skip must not populate exercising: {:?}",
            tests.exercising
        );
        assert!(
            tests
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("overall analysis stopped")),
            "budget skip notes: {:?}",
            tests.notes
        );
        assert!(
            !tests
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("ledger.db unavailable")),
            "budget skip must not claim missing db: {:?}",
            tests.notes
        );
        assert_eq!(contracts.status, "unavailable");
        assert!(
            contracts.items.is_empty(),
            "skip must not populate contracts: {:?}",
            contracts.items
        );
    }

    #[test]
    fn review_one_commit__future_instant__emits_scope_overall() {
        let (_tmp, layout, work, config) = harness_with_storage();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                overall_deadline_override: Some(Instant::now() + Duration::from_millis(1)),
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.kind, "review");
        // No wall-clock budget here on purpose: elapsed time from this test measures how
        // loaded the CI runner is (the same harness takes <5s on an idle dev box and
        // 8-45s on a loaded windows-latest runner), not whether the command honoured the
        // deadline. The structural evidence is the envelope itself -- a review that runs
        // to completion omits `completeness` entirely -- so scope=overall is what proves
        // the near-instant deadline cut the pipeline short.
        assert_eq!(
            env.completeness.as_ref().and_then(|c| c.scope),
            Some(CompletenessScope::Overall),
            "future Instant must set scope=overall: {:?}",
            env.completeness
        );
    }

    #[test]
    fn review_completeness__overall_stop_not_overwritten_by_later_github_skip() {
        let federated = completeness_for_overall(CompletenessStop::Budget, Some(25), "federated");
        let github = completeness_for_overall(CompletenessStop::Budget, Some(25), "github");
        let merged = merge_completeness(Some(federated.clone()), Some(github));
        assert_eq!(
            merged.as_ref().and_then(|c| c.stage.as_deref()),
            Some("federated")
        );
        let history = crate::impact::budget::completeness_for_walk(
            crate::impact::budget::HistoryWalkStop::Budget,
            500,
            10,
            None,
            crate::impact::budget::CompletenessFilter::Default,
            None,
            Some(45),
        );
        let overwritten = merge_completeness(history, Some(federated));
        assert_eq!(
            overwritten.as_ref().and_then(|c| c.stage.as_deref()),
            Some("federated")
        );
        assert_eq!(
            overwritten.as_ref().and_then(|c| c.scope),
            Some(CompletenessScope::Overall)
        );
    }

    #[test]
    fn review_one_commit__overall_expired__emits_core_json_with_scope_overall() {
        let (_tmp, layout, work, config) = harness_with_storage();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                overall_deadline_override: Some(expired_deadline()),
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        let c = env.completeness.expect("completeness");
        assert_eq!(c.scope, Some(CompletenessScope::Overall));
        assert_eq!(c.stop, CompletenessStop::Budget);
        assert_eq!(c.stage.as_deref(), Some("git"));
        assert_eq!(env.kind, "review");
        assert_eq!(env.schema_version, 1);
        assert!(
            env.files_changed.iter().any(|f| f.path == "README.md"),
            "expired overall still lists the range: {:?}",
            env.files_changed
        );
        assert!(
            env.tests
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("overall analysis stopped")),
            "budget skip must not claim missing db: {:?}",
            env.tests.notes
        );
        assert!(
            !env.tests
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("ledger.db unavailable")),
            "budget skip must not claim missing db: {:?}",
            env.tests.notes
        );
    }

    #[test]
    fn review_one_commit__cooperative_stalled_provider__retains_files_changed() {
        let (_tmp, layout, work, config) = harness_with_storage();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                overall_deadline_override: Some(expired_deadline()),
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert!(
            !env.files_changed.is_empty(),
            "range files retained: {:?}",
            env.files_changed
        );
        assert_eq!(
            env.completeness.as_ref().and_then(|c| c.scope),
            Some(CompletenessScope::Overall)
        );
    }

    #[test]
    fn review_ci_bound_head__unchanged_on_overall_stop() {
        let (_tmp, layout, work, config) = harness();
        let head = rev_parse_head(&work);
        write_history(
            &layout,
            &format!(
                r#"[{{"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"a","head":"{head}"}}]"#
            ),
        );
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                overall_deadline_override: Some(expired_deadline()),
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.bound_head.as_deref(), Some(head.as_str()));
        assert_eq!(env.ci_evidence.status, "ok");
        assert_eq!(
            env.completeness.as_ref().and_then(|c| c.scope),
            Some(CompletenessScope::Overall)
        );
    }

    #[test]
    fn review_omitted_timeout__uses_review_default_not_federation_only() {
        assert_eq!(resolve_review_budget_secs(None, 25), 25);
        assert_eq!(Config::default().review.overall_budget_secs, 25);
        assert_eq!(Config::default().federation.scan_timeout_secs, 120);
        assert_ne!(
            Config::default().review.overall_budget_secs,
            Config::default().federation.scan_timeout_secs
        );
    }

    #[test]
    fn github_helpers_consult_deadline_predicate() {
        let src = include_str!("review.rs");
        let load = src
            .split("fn load_github(")
            .nth(1)
            .and_then(|s| s.split("fn github_get_json(").next())
            .unwrap_or("");
        assert!(
            load.contains("github_helpers_should_skip"),
            "load_github must consult the deadline predicate"
        );
        let checks = src
            .split("fn fetch_github_checks(")
            .nth(1)
            .and_then(|s| s.split("fn emit_review(").next())
            .unwrap_or("");
        assert!(
            checks.contains("github_helpers_should_skip"),
            "fetch_github_checks must consult the deadline predicate"
        );
    }

    #[test]
    fn review_timeout_zero__disables_overall_wall_clock() {
        let (_tmp, layout, work, config) = harness();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                timeout: Some(0),
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert!(
            env.completeness
                .as_ref()
                .is_none_or(|c| c.scope != Some(CompletenessScope::Overall)),
            "timeout 0 must not fire overall: {:?}",
            env.completeness
        );
    }

    #[test]
    fn review_human_partial__two_to_four_lines_names_stage() {
        let (_tmp, layout, work, config) = harness();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: false,
                overall_deadline_override: Some(expired_deadline()),
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let lines: Vec<&str> = stdout.lines().collect();
        assert!(
            (2..=4).contains(&lines.len()),
            "human path 2–4 lines, got {}: {stdout}",
            lines.len()
        );
        assert!(
            stdout.contains("overall stop (git)"),
            "partial human names stage: {stdout}"
        );
    }

    #[test]
    fn compose_impact__zero_edges_copies_honesty_notes() {
        use crate::impact::packet::{BlastRadius, ChangedFile, ImpactPacket};
        use crate::index::symbols::{Symbol, SymbolKind};

        let note = "No reverse callers found for bound seeds (native resolution included; zero edges is not isolation)";
        let packet = ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from("src/exec/grouped.rs"),
                status: "Modified".into(),
                symbols: Some(vec![Symbol {
                    name: "CapturedGrouped".into(),
                    kind: SymbolKind::Function,
                    is_public: true,
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start: None,
                    line_end: None,
                    qualified_name: Some("crate::exec::grouped::CapturedGrouped".into()),
                    byte_start: None,
                    byte_end: None,
                    entrypoint_kind: None,
                    metadata: std::collections::BTreeMap::new(),
                }]),
                ..ChangedFile::default()
            }],
            blast_radius: Some(BlastRadius {
                depth_requested: 1,
                depth_applied: 1,
                honesty_notes: vec![note.to_string()],
                ..BlastRadius::default()
            }),
            ..ImpactPacket::default()
        };
        let (blast, symbols) = review_blast_from_packet(&packet, 1, 1, false);
        assert_eq!(blast.edges, 0);
        assert_eq!(blast.nodes, 0);
        assert_eq!(blast.honesty_notes, vec![note.to_string()]);
        assert!(blast.reason.is_none());
        assert_eq!(
            symbols,
            vec!["crate::exec::grouped::CapturedGrouped".to_string()]
        );
        let value = serde_json::to_value(&blast).unwrap();
        assert!(value.get("reason").is_none());
        assert_eq!(value["honestyNotes"][0], note);
        assert!(value.get("edges").is_some());
    }

    #[test]
    fn compose_impact__failure_leaves_honesty_notes_empty() {
        let blast = review_blast_compose_failed(2, 4, true, &"db locked");
        assert!(blast.honesty_notes.is_empty());
        assert_eq!(
            blast.reason.as_deref(),
            Some("impact compose failed: db locked")
        );
        let value = serde_json::to_value(&blast).unwrap();
        assert!(value.get("honestyNotes").is_none());
        assert_eq!(value["reason"], "impact compose failed: db locked");
    }

    #[test]
    fn review_json_honesty_notes_default_when_key_absent() {
        let raw = r#"{"status":"ok","filesScanned":1,"filesTotal":1,"filesCapped":false,"nodes":0,"edges":0}"#;
        let parsed: ReviewBlast = serde_json::from_str(raw).unwrap();
        assert!(parsed.honesty_notes.is_empty());
        let empty = ReviewBlast {
            status: "ok".into(),
            files_scanned: 1,
            files_total: 1,
            files_capped: false,
            nodes: 0,
            edges: 0,
            reason: None,
            honesty_notes: Vec::new(),
        };
        let text = serde_json::to_string(&empty).unwrap();
        assert!(!text.contains("honestyNotes"));
    }

    #[test]
    fn review_human_honesty_note_is_its_own_line() {
        let note = "No reverse callers found for bound seeds (native resolution included; zero edges is not isolation)";
        let env = ReviewEnvelope {
            schema_version: 1,
            kind: "review".into(),
            analysis_mode: "range".into(),
            range: "HEAD~1...HEAD".into(),
            base_ref: "HEAD~1".into(),
            head_ref: "HEAD".into(),
            files_changed: vec![ReviewFileChange {
                path: "src/exec/grouped.rs".into(),
                change_type: "Modified".into(),
                old_path: None,
            }],
            files_changed_truncated: false,
            blast: ReviewBlast {
                status: "ok".into(),
                files_scanned: 1,
                files_total: 1,
                files_capped: false,
                nodes: 0,
                edges: 0,
                reason: None,
                honesty_notes: vec![note.into()],
            },
            affected_symbols: vec!["CapturedGrouped".into()],
            tests: ReviewTests {
                status: "unavailable".into(),
                exercising: vec![],
                untested: vec![],
                notes: None,
            },
            contracts: ReviewContracts {
                status: "unavailable".into(),
                items: vec![],
                truncated: false,
            },
            promised_requirements: ReviewRequirements {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            requirements_files_truncated: false,
            files_intended: None,
            files_unexpected: None,
            files_intended_truncated: false,
            files_unexpected_truncated: false,
            prior_decisions: vec![],
            prior_decisions_truncated: false,
            prior_decisions_rank: None,
            prior_decisions_omitted: None,
            prior_decisions_partial: false,
            prior_decisions_mentions_omitted: None,
            implementation_claims: vec![],
            implementation_claims_truncated: false,
            implementation_claims_rank: None,
            implementation_claims_omitted: None,
            implementation_claims_partial: false,
            implementation_claims_mentions_omitted: None,
            unresolved_findings: ReviewFindings {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            ci_evidence: ReviewCiEvidence {
                status: "unavailable".into(),
                ..ReviewCiEvidence::default()
            },
            coordinated: None,
            completeness: None,
        };
        let mut buf = Vec::new();
        emit_review(&env, false, &mut buf).unwrap();
        let stdout = String::from_utf8(buf).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert!(lines.contains(&note), "note must be its own line: {stdout}");
        assert!(lines.contains(&"Use --json for the agent envelope."));
        assert!(lines.iter().all(|line| !line.contains("Notes:")));
        assert!(!stdout.contains("overall stop"));
    }

    #[test]
    fn review_completeness__history_only_copy_omits_scope() {
        let history = crate::impact::budget::completeness_for_walk(
            crate::impact::budget::HistoryWalkStop::Budget,
            500,
            12,
            None,
            crate::impact::budget::CompletenessFilter::Default,
            None,
            Some(45),
        )
        .expect("walk");
        assert!(history.scope.is_none());
        let env = ReviewEnvelope {
            schema_version: 1,
            kind: "review".into(),
            analysis_mode: "range".into(),
            range: "HEAD~1...HEAD".into(),
            base_ref: "HEAD~1".into(),
            head_ref: "HEAD".into(),
            files_changed: vec![],
            files_changed_truncated: false,
            blast: ReviewBlast {
                status: "ok".into(),
                files_scanned: 1,
                files_total: 1,
                files_capped: false,
                nodes: 0,
                edges: 0,
                reason: Some(blast_reason_for(&history)),
                honesty_notes: Vec::new(),
            },
            affected_symbols: vec![],
            tests: ReviewTests {
                status: "unavailable".into(),
                exercising: vec![],
                untested: vec![],
                notes: None,
            },
            contracts: ReviewContracts {
                status: "unavailable".into(),
                items: vec![],
                truncated: false,
            },
            promised_requirements: ReviewRequirements {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            requirements_files_truncated: false,
            files_intended: None,
            files_unexpected: None,
            files_intended_truncated: false,
            files_unexpected_truncated: false,
            prior_decisions: vec![],
            prior_decisions_truncated: false,
            prior_decisions_rank: None,
            prior_decisions_omitted: None,
            prior_decisions_partial: false,
            prior_decisions_mentions_omitted: None,
            implementation_claims: vec![],
            implementation_claims_truncated: false,
            implementation_claims_rank: None,
            implementation_claims_omitted: None,
            implementation_claims_partial: false,
            implementation_claims_mentions_omitted: None,
            unresolved_findings: ReviewFindings {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            ci_evidence: ReviewCiEvidence {
                status: "unavailable".into(),
                ..ReviewCiEvidence::default()
            },
            coordinated: None,
            completeness: Some(history),
        };
        let json = serde_json::to_value(&env).expect("json");
        assert!(json.get("completeness").is_some(), "{json}");
        assert!(json["completeness"].get("scope").is_none(), "{json}");
        assert_eq!(json["completeness"]["stop"], "budget");
        assert!(
            json["blast"]["reason"]
                .as_str()
                .unwrap_or("")
                .contains("history walk stopped"),
            "{json}"
        );
    }

    #[test]
    fn review_missing_range_is_clap_usage() {
        assert!(parse_cli(&["review"]).is_err());
    }

    #[test]
    fn review_json_is_machine_output() {
        let cli = parse_cli(&["review", "HEAD~1..HEAD", "--json"]).expect("parse");
        assert!(cli.command.is_machine_output());
        assert_eq!(cli.command.command_name(), "review");
    }

    #[test]
    fn review_two_dot_range_normalizes_like_scan_pr() {
        let (base, head, range) = parse_review_range("HEAD~1..HEAD").unwrap();
        assert_eq!(base, "HEAD~1");
        assert_eq!(head, "HEAD");
        assert_eq!(range, "HEAD~1...HEAD");
        let err = parse_review_range("").unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("<RANGE>"), "{msg}");
        assert!(!msg.contains("--pr range"), "{msg}");
    }

    #[test]
    fn review_id_without_backend_is_error() {
        let (_tmp, layout, work, config) = harness();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0304".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_err(), "{result:?}");
        assert!(stdout.is_empty());
        let msg = format!("{}", result.unwrap_err());
        assert!(msg.contains("configured review backend"), "{msg}");
    }

    #[test]
    fn review_json_kind_review_schema_version_1() {
        let (_tmp, layout, work, config) = harness();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.schema_version, 1);
        assert_eq!(env.kind, "review");
        assert_eq!(env.analysis_mode, "range");
        assert_eq!(env.range, "HEAD~1...HEAD");
    }

    #[test]
    fn review_empty_config_promised_none_omits_unexpected() {
        let (_tmp, layout, work, config) = harness();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.promised_requirements.status, "none");
        assert!(env.files_intended.is_none());
        assert!(env.files_unexpected.is_none());
        assert!(!stdout.contains("filesIntended"));
        assert!(!stdout.contains("filesUnexpected"));
        assert!(!stdout.to_ascii_lowercase().contains("coordinated"));
        assert_eq!(env.analysis_mode, "range");
    }

    #[test]
    fn review_does_not_rewrite_latest_impact_json() {
        let (_tmp, layout, work, config) = harness();
        let impact = layout.reports_dir().join("latest-impact.json");
        assert!(!impact.exists());
        let (result, _) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(!impact.exists());

        let (_tmp2, layout2, work2, config2) = harness_with_storage();
        let impact2 = layout2.reports_dir().join("latest-impact.json");
        let (result2, _) = run(
            &layout2,
            &work2,
            &config2,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                ..Default::default()
            },
        );
        assert!(result2.is_ok(), "{result2:?}");
        assert!(!impact2.exists());
    }

    #[test]
    fn review_missing_db_fields_unavailable() {
        let (_tmp, layout, work, config) = harness();
        assert!(!layout.state_subdir().join("ledger.db").exists());
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.blast.status, "unavailable");
        assert!(env.blast.reason.as_deref().unwrap().contains("ledger.db"));
        assert_eq!(env.tests.status, "unavailable");
        assert_eq!(env.contracts.status, "unavailable");
    }

    #[test]
    fn review_expected_path_globs_classifies_intended_and_unexpected() {
        let (tmp, layout, work, mut config) = harness();
        fs::write(tmp.path().join("keep.rs"), "fn k() {}\n").unwrap();
        fs::write(tmp.path().join("skip.md"), "x\n").unwrap();
        assert!(
            git(tmp.path(), &["add", "keep.rs", "skip.md"])
                .status
                .success()
        );
        assert!(git(tmp.path(), &["commit", "-m", "two"]).status.success());
        config.review.expected_path_globs = vec!["*.rs".to_string()];
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        let intended = env.files_intended.expect("intended");
        let unexpected = env.files_unexpected.expect("unexpected");
        assert!(
            intended.iter().any(|p| p.ends_with("keep.rs")),
            "{intended:?}"
        );
        assert!(
            unexpected.iter().any(|p| p.ends_with("skip.md")),
            "{unexpected:?}"
        );
    }

    #[test]
    fn review_requirements_files_loads_and_skips_missing() {
        let (tmp, layout, work, mut config) = harness();
        let req = tmp.path().join("reqs.md");
        fs::write(&req, "Must touch src/review.rs\n").unwrap();
        config.review.requirements_files = vec![
            req.to_string_lossy().into_owned(),
            tmp.path()
                .join("missing-req.md")
                .to_string_lossy()
                .into_owned(),
        ];
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.promised_requirements.status, "ok");
        assert_eq!(env.promised_requirements.items.len(), 1);
        assert!(
            env.promised_requirements.items[0]
                .text
                .contains("src/review.rs")
        );
    }

    #[test]
    fn review_conductor_resolves_track_spec() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        let track = root.join("0304-AgentReviewPacket");
        fs::create_dir_all(&track).unwrap();
        fs::write(
            track.join("spec.md"),
            "## 1. Objective\n\nShip review.\n\n## 7. Definition of Done\n\n- [ ] DoD-1\n",
        )
        .unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0304".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        let coord = env.coordinated.expect("coordinated");
        assert_eq!(coord.track_id, "0304-AgentReviewPacket");
        assert!(
            env.promised_requirements
                .items
                .iter()
                .any(|i| i.text.contains("Ship review"))
        );
        assert!(
            env.promised_requirements
                .items
                .iter()
                .any(|i| i.text.contains("DoD-1"))
        );
        assert_eq!(env.unresolved_findings.status, "ok");
        assert!(env.unresolved_findings.items.is_empty());
    }

    fn write_history(layout: &Layout, json: &str) {
        fs::create_dir_all(layout.reports_dir().as_std_path()).unwrap();
        fs::write(
            layout.reports_dir().join(VERIFY_HISTORY).as_std_path(),
            json,
        )
        .unwrap();
    }

    fn rev_parse_head(work: &Path) -> String {
        String::from_utf8_lossy(&git(work, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_ascii_lowercase()
    }

    fn write_history_rows(layout: &Layout, rows: &[serde_json::Value]) {
        write_history(layout, &serde_json::to_string(rows).expect("history json"));
    }

    fn load_ci_for_test(
        layout: &Layout,
        work: &Path,
        bound_head: Option<&str>,
        files_changed_len: usize,
    ) -> ReviewCiEvidence {
        let cancel = AtomicBool::new(false);
        load_ci_evidence(
            layout,
            &Config::default().review,
            work,
            None,
            true,
            bound_head,
            files_changed_len,
            DeadlineCancel {
                deadline: None,
                cancel: &cancel,
            },
        )
    }

    #[test]
    fn review_ci_unbound_history_is_not_ok_on_empty_range() {
        let (_tmp, layout, work, config) = harness();
        write_history(
            &layout,
            r#"[{"timestamp":"2026-07-14T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"abc"}]"#,
        );
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.status, "unavailable");
        assert!(
            env.ci_evidence.items.is_empty(),
            "{:?}",
            env.ci_evidence.items
        );
        assert_eq!(env.ci_evidence.historical.len(), 1);
        assert!(
            env.ci_evidence
                .historical
                .iter()
                .any(|i| matches!(i, ReviewCiItem::VerifyHistory { passed: true, .. }))
        );
        let bound = env.ci_evidence.bound_head.as_deref().expect("boundHead");
        assert_eq!(bound.len(), 40, "{bound}");
        assert!(
            bound
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "{bound}"
        );
        assert_eq!(bound, rev_parse_head(&work));
    }

    #[test]
    fn review_ci_two_head_records_bind_only_target() {
        let (_tmp, layout, work, config) = harness();
        let head_a = rev_parse_head(&work);
        let head_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let json = format!(
            r#"[{{"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"a","head":"{head_a}"}},{{"timestamp":"2026-09-08T00:00:00Z","passed":false,"duration_secs":2,"tx_id":"b","head":"{head_b}"}}]"#
        );
        write_history(&layout, &json);
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.status, "ok");
        assert_eq!(env.ci_evidence.items.len(), 1);
        match &env.ci_evidence.items[0] {
            ReviewCiItem::VerifyHistory { head, tx_id, .. } => {
                assert_eq!(head.as_deref(), Some(head_a.as_str()));
                assert_eq!(tx_id.as_deref(), Some("a"));
            }
            other => panic!("expected bound history, got {other:?}"),
        }
        assert_eq!(env.ci_evidence.historical.len(), 1);
        match &env.ci_evidence.historical[0] {
            ReviewCiItem::VerifyHistory { tx_id, .. } => {
                assert_eq!(tx_id.as_deref(), Some("b"));
            }
            other => panic!("expected historical, got {other:?}"),
        }
        assert_eq!(env.ci_evidence.bound_head.as_deref(), Some(head_a.as_str()));
    }

    #[test]
    fn review_ci_changed_range_without_bound_head_is_unverified() {
        let (_tmp, layout, work, config) = harness();
        write_history(
            &layout,
            r#"[{"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"abc"}]"#,
        );
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.status, "unverified");
        assert!(env.ci_evidence.items.is_empty());
        assert_eq!(env.ci_evidence.historical.len(), 1);
    }

    #[test]
    fn review_ci_missing_history_on_changed_range_is_unverified() {
        let (_tmp, layout, work, config) = harness();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.status, "unverified");
        assert!(env.ci_evidence.items.is_empty());
        assert!(env.ci_evidence.historical.is_empty());
    }

    #[test]
    fn review_ci_corrupt_history_is_unavailable() {
        let (_tmp, layout, work, config) = harness();
        write_history(&layout, "{not-valid-verify-history");
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.status, "unavailable");
        assert!(env.ci_evidence.items.is_empty());
        assert!(env.ci_evidence.historical.is_empty());
        let after = fs::read_to_string(layout.reports_dir().join(VERIFY_HISTORY).as_std_path())
            .expect("history file");
        assert_eq!(after, "{not-valid-verify-history");
    }

    #[test]
    fn review_ci_current_and_historical_no_check_rows_are_separate() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"current-nc","head":head.as_str(),"no_checks":"documents-only"}),
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":true,"duration_secs":2,"tx_id":"history-nc","head":other,"no_checks":"no-examined-changes"}),
                json!({"timestamp":"2026-09-07T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"unbound-nc","no_checks":"git-unavailable"}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&head), 0);
        assert_eq!(ci.status, "unverified");
        assert!(ci.items.is_empty());
        assert!(ci.historical.is_empty());
        assert_eq!(ci.no_checks.len(), 1);
        assert_eq!(ci.no_checks[0].reason, "documents-only");
        assert_eq!(ci.no_checks[0].tx_id.as_deref(), Some("current-nc"));
        assert_eq!(ci.no_checks[0].head.as_deref(), Some(head.as_str()));
        assert_eq!(ci.no_checks[0].timestamp, "2026-09-09T00:00:00Z");
        assert_eq!(ci.no_checks[0].duration_secs, 3);
        assert_eq!(ci.historical_no_checks.len(), 2);
        assert!(ci.historical_no_checks.iter().any(|item| {
            item.tx_id.as_deref() == Some("history-nc") && item.reason == "no-examined-changes"
        }));
        assert!(ci.historical_no_checks.iter().any(|item| {
            item.tx_id.as_deref() == Some("unbound-nc") && item.reason == "git-unavailable"
        }));
        assert!(!ci.no_checks_truncated);
        assert!(!ci.historical_no_checks_truncated);
    }

    #[test]
    fn review_ci_historical_no_checks_never_set_current_status() {
        let (_tmp, layout, work, _config) = harness();
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"other-head","head":other,"no_checks":"documents-only"}),
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"unbound","no_checks":"no-steps-planned"}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&rev_parse_head(&work)), 0);
        assert_eq!(ci.status, "unavailable");
        assert!(ci.items.is_empty());
        assert!(ci.historical.is_empty());
        assert!(ci.no_checks.is_empty());
        assert_eq!(ci.historical_no_checks.len(), 2);
    }

    #[test]
    fn review_ci_current_marked_with_real_item_is_ok_and_kept_separate() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"real","head":head.as_str()}),
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"marked","head":head.as_str(),"no_checks":"ignored-paths-only"}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&head), 1);
        assert_eq!(ci.status, "ok");
        assert_eq!(ci.items.len(), 1);
        assert!(matches!(
            &ci.items[0],
            ReviewCiItem::VerifyHistory {
                passed: true,
                tx_id: Some(tx_id),
                ..
            } if tx_id == "real"
        ));
        assert_eq!(ci.no_checks.len(), 1);
        assert_eq!(ci.no_checks[0].reason, "ignored-paths-only");
        assert!(ci.historical.is_empty());
        assert!(ci.historical_no_checks.is_empty());
    }

    #[test]
    fn review_ci_mixed_rows_at_cap_are_capped_independently() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let mut rows = Vec::new();
        for i in 0..12 {
            rows.push(json!({"timestamp":format!("2026-09-01T00:00:{i:02}Z"),"passed":i % 2 == 0,"duration_secs":1,"tx_id":format!("current-real-{i}"),"head":head.as_str()}));
            rows.push(json!({"timestamp":format!("2026-09-02T00:00:{i:02}Z"),"passed":true,"duration_secs":0,"tx_id":format!("current-nc-{i}"),"head":head.as_str(),"no_checks":"documents-only"}));
            rows.push(json!({"timestamp":format!("2026-09-03T00:00:{i:02}Z"),"passed":true,"duration_secs":1,"tx_id":format!("history-real-{i}"),"head":other}));
            rows.push(json!({"timestamp":format!("2026-09-04T00:00:{i:02}Z"),"passed":true,"duration_secs":0,"tx_id":format!("history-nc-{i}"),"head":other,"no_checks":"documents-only"}));
        }
        write_history_rows(&layout, &rows);
        let ci = load_ci_for_test(&layout, &work, Some(&head), 1);
        assert_eq!(ci.status, "ok");
        assert_eq!(ci.items.len(), MAX_CI);
        assert_eq!(ci.no_checks.len(), MAX_CI);
        assert_eq!(ci.historical.len(), MAX_CI);
        assert_eq!(ci.historical_no_checks.len(), MAX_CI);
        assert!(ci.truncated);
        assert!(ci.no_checks_truncated);
        assert!(ci.historical_truncated);
        assert!(ci.historical_no_checks_truncated);
        assert_eq!(
            ci.items.first().and_then(|item| match item {
                ReviewCiItem::VerifyHistory { tx_id, .. } => tx_id.as_deref(),
                ReviewCiItem::GithubCheck { .. } => None,
            }),
            Some("current-real-11")
        );
        assert_eq!(
            ci.no_checks.first().and_then(|item| item.tx_id.as_deref()),
            Some("current-nc-11")
        );
        assert_eq!(
            ci.historical.first().and_then(|item| match item {
                ReviewCiItem::VerifyHistory { tx_id, .. } => tx_id.as_deref(),
                ReviewCiItem::GithubCheck { .. } => None,
            }),
            Some("history-real-11")
        );
        assert_eq!(
            ci.historical_no_checks
                .first()
                .and_then(|item| item.tx_id.as_deref()),
            Some("history-nc-11")
        );
        let current_ids: Vec<&str> = ci
            .items
            .iter()
            .filter_map(|item| match item {
                ReviewCiItem::VerifyHistory { tx_id, .. } => tx_id.as_deref(),
                ReviewCiItem::GithubCheck { .. } => None,
            })
            .collect();
        assert!(!current_ids.contains(&"current-real-0"));
        assert!(!current_ids.contains(&"current-real-1"));
    }

    #[test]
    fn review_ci_shows_coverage_and_an_old_row_as_not_recorded() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let fast = json!({"scope":"fast","baseRef":"main","baseCommit":"1a2b3c4d"});
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":1,"head":head.as_str(),"coverage":fast}),
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":false,"duration_secs":1,"head":head.as_str()}),
                json!({"timestamp":"2026-09-07T00:00:00Z","passed":true,"duration_secs":0,"head":head.as_str(),"no_checks":"documents-only","coverage":{"scope":"fast"}}),
                json!({"timestamp":"2026-09-06T00:00:00Z","passed":true,"duration_secs":1,"head":other,"coverage":{"scope":"configured"}}),
                json!({"timestamp":"2026-09-05T00:00:00Z","passed":true,"duration_secs":0,"head":other,"no_checks":"documents-only","coverage":{"scope":"command"}}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&head), 1);
        let value = serde_json::to_value(&ci).expect("json");
        assert_eq!(value["items"][0]["coverage"], fast, "{value}");
        assert!(value["items"][1].get("coverage").is_none(), "{value}");
        assert_eq!(value["noChecks"][0]["coverage"]["scope"], "fast");
        assert_eq!(value["historical"][0]["coverage"]["scope"], "configured");
        assert_eq!(
            value["historicalNoChecks"][0]["coverage"]["scope"],
            "command"
        );
        assert_eq!(
            current_runs_line(&ci).as_deref(),
            Some(
                "Saved verification of this commit: passed, quick check since main (1a2b3c4); failed, scope not recorded; no checks ran, quick check."
            )
        );
    }

    #[test]
    fn review_ci_failing_row_with_marker_stays_ordinary_failure() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":false,"duration_secs":2,"tx_id":"fail-current","head":head.as_str(),"no_checks":"documents-only"}),
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":false,"duration_secs":1,"tx_id":"fail-history","head":other,"no_checks":"documents-only"}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&head), 1);
        assert_eq!(ci.status, "ok");
        assert_eq!(ci.items.len(), 1);
        assert!(matches!(
            &ci.items[0],
            ReviewCiItem::VerifyHistory {
                passed: false,
                tx_id: Some(tx_id),
                ..
            } if tx_id == "fail-current"
        ));
        assert_eq!(ci.historical.len(), 1);
        assert!(matches!(
            &ci.historical[0],
            ReviewCiItem::VerifyHistory {
                passed: false,
                tx_id: Some(tx_id),
                ..
            } if tx_id == "fail-history"
        ));
        assert!(ci.no_checks.is_empty());
        assert!(ci.historical_no_checks.is_empty());
        let value = serde_json::to_value(&ci).expect("json");
        assert!(value.get("noChecks").is_none(), "{value}");
        assert!(value.get("historicalNoChecks").is_none(), "{value}");
    }

    #[test]
    fn review_ci_unknown_and_empty_no_check_reasons_become_unknown() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"raw","head":head.as_str(),"no_checks":"SECRET raw log text"}),
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":true,"duration_secs":0,"tx_id":"empty","head":head.as_str(),"no_checks":""}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&head), 0);
        assert_eq!(ci.status, "unverified");
        assert_eq!(ci.no_checks.len(), 2);
        let reasons: Vec<&str> = ci
            .no_checks
            .iter()
            .map(|item| item.reason.as_str())
            .collect();
        assert_eq!(reasons, ["unknown", "unknown"]);
        let text = serde_json::to_string(&ci).expect("json");
        assert!(!text.contains("SECRET"), "{text}");
        assert!(text.contains("\"reason\":\"unknown\""), "{text}");
    }

    #[test]
    fn review_ci_null_or_missing_marker_is_ordinary_history() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"null","head":head.as_str(),"no_checks":null}),
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"missing","head":head.as_str()}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&head), 1);
        assert_eq!(ci.status, "ok");
        assert_eq!(ci.items.len(), 2);
        assert!(ci.no_checks.is_empty());
        assert!(ci.historical_no_checks.is_empty());
    }

    #[test]
    fn review_ci_non_string_no_checks_marker_is_corrupt() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        let raw = format!(
            r#"[{{"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"bad","head":"{head}","no_checks":5}}]"#
        );
        write_history(&layout, &raw);
        let ci = load_ci_for_test(&layout, &work, Some(&head), 1);
        assert_eq!(ci.status, "unavailable");
        assert_eq!(ci.bound_head.as_deref(), Some(head.as_str()));
        assert!(ci.items.is_empty());
        assert!(ci.historical.is_empty());
        assert!(ci.no_checks.is_empty());
        assert!(ci.historical_no_checks.is_empty());
        assert!(!ci.truncated);
        assert!(!ci.no_checks_truncated);
        assert!(!ci.historical_no_checks_truncated);
        let after = fs::read_to_string(layout.reports_dir().join(VERIFY_HISTORY).as_std_path())
            .expect("history file");
        assert_eq!(after, raw);
    }

    #[test]
    fn review_ci_unmarked_history_json_is_byte_identical() {
        let (_tmp, layout, work, _config) = harness();
        let head = rev_parse_head(&work);
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        write_history_rows(
            &layout,
            &[
                json!({"timestamp":"2026-09-08T00:00:00Z","passed":false,"duration_secs":2,"tx_id":"b","head":other}),
                json!({"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"a","head":head.as_str()}),
            ],
        );
        let ci = load_ci_for_test(&layout, &work, Some(&head), 2);
        let serialized = serde_json::to_string(&ci).expect("json");
        let expected = format!(
            r#"{{"status":"ok","items":[{{"kind":"verifyHistory","timestamp":"2026-09-09T00:00:00Z","passed":true,"durationSecs":3,"txId":"a","head":"{head}"}}],"boundHead":"{head}","historical":[{{"kind":"verifyHistory","timestamp":"2026-09-08T00:00:00Z","passed":false,"durationSecs":2,"txId":"b","head":"{other}"}}]}}"#
        );
        assert_eq!(serialized, expected);
        assert!(!serialized.contains("noChecks"));
        assert!(!serialized.contains("historicalNoChecks"));
        assert!(!serialized.contains("Truncated"));
        assert!(!serialized.contains("truncated"));
    }

    #[test]
    fn review_ci_sort_is_timestamp_not_debug() {
        let older = ReviewCiItem::VerifyHistory {
            timestamp: "2026-01-01T00:00:00Z".into(),
            passed: true,
            duration_secs: 1,
            tx_id: Some("zzz".into()),
            head: None,
            coverage: None,
        };
        let newer = ReviewCiItem::VerifyHistory {
            timestamp: "2026-09-01T00:00:00Z".into(),
            passed: true,
            duration_secs: 1,
            tx_id: Some("aaa".into()),
            head: None,
            coverage: None,
        };
        let check = ReviewCiItem::GithubCheck {
            name: "ci".into(),
            conclusion: Some("success".into()),
            html_url: None,
        };
        let debug_order = {
            let mut v = vec![older.clone(), newer.clone(), check.clone()];
            v.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
            v
        };
        let mut items = vec![older.clone(), newer.clone(), check.clone()];
        sort_ci_items(&mut items);
        assert_ne!(
            items, debug_order,
            "pin must use a pair that Debug-sort would invert"
        );
        match &items[..] {
            [
                ReviewCiItem::VerifyHistory { tx_id: Some(a), .. },
                ReviewCiItem::VerifyHistory { tx_id: Some(b), .. },
                ReviewCiItem::GithubCheck { name, .. },
            ] => {
                assert_eq!(a, "aaa");
                assert_eq!(b, "zzz");
                assert_eq!(name, "ci");
            }
            other => panic!("kind-rank order: {other:?}"),
        }
    }

    #[test]
    fn review_ci_github_pr_sha_binds_only_when_equals_bound_head() {
        let bound = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(github_checks_target_bound(bound, Some(bound)));
        assert!(github_checks_target_bound(
            &bound.to_ascii_uppercase(),
            Some(bound)
        ));
        assert!(!github_checks_target_bound(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            Some(bound)
        ));
        assert!(!github_checks_target_bound(bound, None));
        assert!(!github_checks_target_bound(bound, Some("")));
    }

    #[test]
    fn review_range_head_not_head_lists_range_files() {
        let (tmp, layout, work, config) = harness();
        fs::write(tmp.path().join("mid.rs"), "fn mid() {}\n").unwrap();
        assert!(git(tmp.path(), &["add", "mid.rs"]).status.success());
        assert!(git(tmp.path(), &["commit", "-m", "mid"]).status.success());
        let mid = String::from_utf8_lossy(&git(tmp.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        fs::write(tmp.path().join("later.rs"), "fn later() {}\n").unwrap();
        assert!(git(tmp.path(), &["add", "later.rs"]).status.success());
        assert!(git(tmp.path(), &["commit", "-m", "later"]).status.success());
        let first = String::from_utf8_lossy(&git(tmp.path(), &["rev-parse", "HEAD~2"]).stdout)
            .trim()
            .to_string();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: format!("{first}..{mid}"),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        let paths: Vec<&str> = env.files_changed.iter().map(|f| f.path.as_str()).collect();
        assert!(
            paths.iter().any(|p| p.ends_with("mid.rs")),
            "expected mid.rs in {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.ends_with("later.rs")),
            "later.rs is after range head: {paths:?}"
        );
    }

    #[test]
    fn review_parse_origin_owner_repo_https_and_ssh() {
        assert_eq!(
            parse_origin_owner_repo("https://github.com/acme/widgets.git").as_deref(),
            Some("acme/widgets")
        );
        assert_eq!(
            parse_origin_owner_repo("git@github.com:acme/widgets.git").as_deref(),
            Some("acme/widgets")
        );
        assert!(parse_origin_owner_repo("not-a-remote").is_none());
    }

    #[test]
    fn review_stem_is_basename_without_extension() {
        assert_eq!(
            path_stem("src/commands/review.rs").as_deref(),
            Some("review")
        );
        assert_eq!(path_stem("README").as_deref(), Some("README"));
    }

    #[test]
    fn review_requirements_trims_comma_whitespace() {
        let (tmp, layout, work, config) = harness();
        let req = tmp.path().join("spaced.md");
        fs::write(&req, "Need keep.rs\n").unwrap();
        let padded = format!("  {}  ", req.display());
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: vec![padded],
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.promised_requirements.status, "ok");
        assert_eq!(env.promised_requirements.items.len(), 1);
        assert!(
            env.promised_requirements.items[0]
                .text
                .contains("Need keep.rs")
        );
    }

    #[test]
    fn review_conductor_clean_status_ok() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        let track = root.join("0304-AgentReviewPacket");
        fs::create_dir_all(&track).unwrap();
        fs::write(track.join("spec.md"), "## Objective\n\nClean.\n").unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0304".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.unresolved_findings.status, "ok");
        assert!(env.unresolved_findings.items.is_empty());
        assert!(
            !stdout.contains("\"status\":\"none\"") || env.promised_requirements.status == "ok"
        );
    }

    #[test]
    fn review_conductor_skips_folded_and_ai_review_bundle() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        let track = root.join("0304-AgentReviewPacket");
        fs::create_dir_all(&track).unwrap();
        fs::write(track.join("spec.md"), "## Objective\n\nShip.\n").unwrap();
        fs::write(
            track.join("AI-review.md"),
            "| agy-B-01 | Blocker | bundle dupe | open |\n",
        )
        .unwrap();
        fs::write(
            track.join("agy-review.md"),
            "| agy-M-01 | Major | historical | Agree — fold |\n",
        )
        .unwrap();
        fs::write(track.join("review.md"), "| P1 | open | real leftover |\n").unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0304".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.unresolved_findings.status, "ok");
        assert_eq!(env.unresolved_findings.items.len(), 1);
        assert!(
            env.unresolved_findings.items[0]
                .title
                .contains("real leftover"),
            "{:?}",
            env.unresolved_findings.items
        );
        assert!(
            !env.unresolved_findings
                .items
                .iter()
                .any(|i| i.source == "AI-review.md" || i.title.contains("Agree — fold")),
            "{:?}",
            env.unresolved_findings.items
        );
    }

    #[test]
    fn review_conductor_row_disclosed_stays_open() {
        assert!(conductor_finding_row_is_open(
            "| M-01 | Medium | open | disclosed later |"
        ));
    }

    #[test]
    fn review_conductor_row_unfolded_stays_open() {
        assert!(conductor_finding_row_is_open(
            "| M-01 | Medium | open | unfolded |"
        ));
    }

    #[test]
    fn review_conductor_row_closed_cell_is_closed() {
        assert!(!conductor_finding_row_is_open(
            "| M-01 | Medium | closed | done |"
        ));
        assert!(!conductor_finding_row_is_open(
            "| agy-M-01 | Major | historical | Agree — fold |"
        ));
        assert!(!conductor_finding_row_is_open(
            "| P1 | verified_fixed | leftover |"
        ));
        assert!(!conductor_finding_row_is_open(
            "| M-01 | Medium | open | Agree — fold |"
        ));
        assert!(!conductor_finding_row_is_open(
            "| - [ ] | Blocker | closed | done |"
        ));
        assert!(!conductor_finding_row_is_open(
            "| M-02 | Medium | declined | leftover |"
        ));
        assert!(!conductor_finding_row_is_open(
            "| M-03 | Medium | resolved | leftover |"
        ));
        assert!(!conductor_finding_row_is_open(
            "| M-04 | Medium | open | agree - fold |"
        ));
    }

    #[test]
    fn review_conductor_row_markdown_formatted_closed_is_closed() {
        assert!(!conductor_finding_row_is_open(
            "| R1-01 | medium | open | **verified_fixed** |"
        ));
        assert!(conductor_finding_row_is_open(
            "| R1-02 | medium | **open** | leftover |"
        ));
    }

    #[test]
    fn review_conductor_row_separator_and_unknown_status_dropped() {
        assert!(!conductor_finding_row_is_open("|---|---|"));
        assert!(!conductor_finding_row_is_open(
            "| M-01 | Medium | wontfix |"
        ));
        assert!(!conductor_finding_row_is_open("| ID | Sev | Status |"));
    }

    #[test]
    fn review_conductor_row_description_closed_stays_open() {
        assert!(conductor_finding_row_is_open(
            "| M-01 | Medium | open | Handle socket that was closed abruptly |"
        ));
    }

    #[test]
    fn review_github_omitted_id_not_attempted() {
        let (_tmp, layout, work, mut config) = harness();
        config.review.github.enabled = true;
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert!(
            !env.unresolved_findings
                .items
                .iter()
                .any(|i| i.source == "github"),
            "{:?}",
            env.unresolved_findings.items
        );
        assert!(
            !stdout.contains("must be a numeric pull number"),
            "{stdout}"
        );
    }

    #[test]
    fn review_github_slug_id_not_attempted_when_conductor_ok() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        let track = root.join("0304-AgentReviewPacket");
        fs::create_dir_all(&track).unwrap();
        fs::write(track.join("spec.md"), "## Objective\n\nShip.\n").unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        config.review.github.enabled = true;
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0304-AgentReviewPacket".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(
            env.coordinated.as_ref().map(|c| c.track_id.as_str()),
            Some("0304-AgentReviewPacket")
        );
        assert!(
            !env.unresolved_findings
                .items
                .iter()
                .any(|i| i.source == "github" || i.title.contains("must be a numeric")),
            "{:?}",
            env.unresolved_findings.items
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn review_github_leading_zero_id_skips_github_when_conductor_resolves() {
        let _token = TempEnv::set("GITHUB_TOKEN", "dummy-not-used");
        let _gh = TempEnv::remove("GH_TOKEN");
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        let track = root.join("0304-AgentReviewPacket");
        fs::create_dir_all(&track).unwrap();
        fs::write(track.join("spec.md"), "## Objective\n\nShip.\n").unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        config.review.github.enabled = true;
        config.review.github.repo.clear();
        config.review.ci.github_checks = true;
        assert_eq!("0304".parse::<u64>().ok(), Some(304));
        assert!(should_fetch_github_checks(&config.review));
        assert!(suppress_github_http(true, "ok"));
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0304".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(
            env.coordinated.as_ref().map(|c| c.track_id.as_str()),
            Some("0304-AgentReviewPacket")
        );
        assert!(
            !env.unresolved_findings
                .items
                .iter()
                .any(|i| { i.source == "github" || i.title.contains("github repo unparseable") }),
            "{:?}",
            env.unresolved_findings.items
        );
        assert!(
            !env.ci_evidence
                .items
                .iter()
                .any(|i| matches!(i, ReviewCiItem::GithubCheck { .. })),
            "{:?}",
            env.ci_evidence.items
        );
    }

    #[test]
    fn review_conductor_numeric_pr_miss_is_none_when_github_on() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        fs::create_dir_all(&root).unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        config.review.github.enabled = true;
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("323".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert!(env.coordinated.is_none());
        assert!(
            !env.unresolved_findings
                .items
                .iter()
                .any(|i| i.source == "conductor"),
            "{:?}",
            env.unresolved_findings.items
        );
    }

    #[test]
    fn review_conductor_numeric_miss_unavailable_when_github_off() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        fs::create_dir_all(&root).unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        config.review.github.enabled = false;
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("323".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.unresolved_findings.status, "unavailable");
        assert!(
            env.unresolved_findings
                .items
                .iter()
                .any(|i| i.source == "conductor" && i.severity.as_deref() == Some("unavailable")),
            "{:?}",
            env.unresolved_findings.items
        );
    }

    #[test]
    fn review_github_slug_id_not_attempted_when_conductor_misses() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        fs::create_dir_all(&root).unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        config.review.github.enabled = true;
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0999-NoSuch".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert!(env.coordinated.is_none());
        assert_eq!(env.unresolved_findings.status, "unavailable");
        assert!(
            env.unresolved_findings
                .items
                .iter()
                .any(|i| i.source == "conductor" && i.title.contains("no conductor track matching")),
            "{:?}",
            env.unresolved_findings.items
        );
        assert!(
            !env.unresolved_findings
                .items
                .iter()
                .any(|i| i.source == "github" || i.title.contains("must be a numeric")),
            "{:?}",
            env.unresolved_findings.items
        );
        assert!(
            !stdout.contains("must be a numeric pull number"),
            "{stdout}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn review_conductor_ambiguous_prefix_is_unavailable_even_when_github_on() {
        let _token = TempEnv::set("GITHUB_TOKEN", "dummy-not-used");
        let _gh = TempEnv::remove("GH_TOKEN");
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        let first = root.join("0304-AgentReviewPacket");
        let second = root.join("0304-OtherTrack");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(first.join("spec.md"), "## Objective\n\nShip.\n").unwrap();
        fs::write(second.join("spec.md"), "## Objective\n\nOther.\n").unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        config.review.github.enabled = true;
        config.review.github.repo.clear();
        config.review.ci.github_checks = true;
        assert!(should_fetch_github_checks(&config.review));
        assert!(suppress_github_http(false, "unavailable"));
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("0304".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert!(env.coordinated.is_none());
        assert_eq!(env.unresolved_findings.status, "unavailable");
        assert!(
            env.unresolved_findings.items.iter().any(|i| {
                i.source == "conductor"
                    && i.severity.as_deref() == Some("unavailable")
                    && i.title.contains("ambiguous conductor track prefix")
            }),
            "{:?}",
            env.unresolved_findings.items
        );
        assert!(
            !env.unresolved_findings
                .items
                .iter()
                .any(|i| { i.source == "github" || i.title.contains("github repo unparseable") }),
            "{:?}",
            env.unresolved_findings.items
        );
        assert!(
            !env.ci_evidence
                .items
                .iter()
                .any(|i| matches!(i, ReviewCiItem::GithubCheck { .. })),
            "{:?}",
            env.ci_evidence.items
        );
    }

    #[test]
    fn review_github_http_suppressed_for_resolved_or_unavailable() {
        assert!(suppress_github_http(true, "ok"));
        assert!(suppress_github_http(true, "none"));
        assert!(suppress_github_http(false, "unavailable"));
        assert!(!suppress_github_http(false, "none"));
        assert!(!suppress_github_http(false, "ok"));
    }

    /// R-0306-L02: `github.enabled=false` AND-gate is proved by
    /// `should_fetch_github_checks`, not by an empty `GithubCheck` list.
    #[test]
    fn review_ci_github_checks_ignored_when_github_disabled() {
        let (tmp, layout, work, mut config) = harness();
        let root = tmp.path().join("conductor");
        fs::create_dir_all(&root).unwrap();
        config.review.conductor.root = root.to_string_lossy().into_owned();
        config.review.github.enabled = false;
        config.review.github.repo = "owner/repo".to_string();
        config.review.ci.github_checks = true;
        assert!(!should_fetch_github_checks(&config.review));
        write_history(
            &layout,
            r#"[{"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"abc"}]"#,
        );
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("1".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.status, "unverified");
        assert!(env.ci_evidence.items.is_empty());
        assert!(
            env.ci_evidence
                .historical
                .iter()
                .any(|i| matches!(i, ReviewCiItem::VerifyHistory { passed: true, .. }))
        );
        assert!(
            !env.ci_evidence
                .items
                .iter()
                .any(|i| matches!(i, ReviewCiItem::GithubCheck { .. })),
            "{:?}",
            env.ci_evidence.items
        );
        assert!(
            !env.ci_evidence
                .historical
                .iter()
                .any(|i| matches!(i, ReviewCiItem::GithubCheck { .. })),
            "{:?}",
            env.ci_evidence.historical
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn review_ci_github_checks_skipped_when_no_token() {
        let _token = TempEnv::remove("GITHUB_TOKEN");
        let _gh = TempEnv::remove("GH_TOKEN");
        let (_tmp, layout, work, mut config) = harness();
        config.review.github.enabled = true;
        config.review.github.repo = "owner/repo".to_string();
        config.review.ci.github_checks = true;
        assert!(should_fetch_github_checks(&config.review));
        write_history(
            &layout,
            r#"[{"timestamp":"2026-09-09T00:00:00Z","passed":true,"duration_secs":3,"tx_id":"abc"}]"#,
        );
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: Some("1".to_string()),
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.ci_evidence.status, "unverified");
        assert!(env.ci_evidence.items.is_empty());
        assert!(
            env.ci_evidence
                .historical
                .iter()
                .any(|i| matches!(i, ReviewCiItem::VerifyHistory { passed: true, .. }))
        );
        assert!(
            !env.ci_evidence
                .items
                .iter()
                .any(|i| matches!(i, ReviewCiItem::GithubCheck { .. })),
            "{:?}",
            env.ci_evidence.items
        );
    }

    #[test]
    fn review_blast_ok_with_seeded_ledger() {
        let (_tmp, layout, work, config) = harness();
        {
            StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
        }
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        assert_eq!(env.blast.status, "ok", "{stdout}");
        assert_eq!(env.blast.files_total, env.files_changed.len());
        assert!(!env.blast.files_capped);
        assert_eq!(env.ci_evidence.status, "unverified");
        assert!(!stdout.contains("\"filesChangedTruncated\""));
    }

    #[test]
    fn review_range_head_not_head_blast_follows_range() {
        let (tmp, layout, work, config) = harness();
        {
            StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
        }
        fs::write(tmp.path().join("mid.rs"), "pub fn mid_only_fn() {}\n").unwrap();
        assert!(git(tmp.path(), &["add", "mid.rs"]).status.success());
        assert!(git(tmp.path(), &["commit", "-m", "mid"]).status.success());
        let mid = String::from_utf8_lossy(&git(tmp.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        fs::write(tmp.path().join("later.rs"), "pub fn later_only_fn() {}\n").unwrap();
        assert!(git(tmp.path(), &["add", "later.rs"]).status.success());
        assert!(git(tmp.path(), &["commit", "-m", "later"]).status.success());
        let first = String::from_utf8_lossy(&git(tmp.path(), &["rev-parse", "HEAD~2"]).stdout)
            .trim()
            .to_string();
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: format!("{first}..{mid}"),
                json: true,
                requirements: Vec::new(),
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        let paths: Vec<&str> = env.files_changed.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.iter().any(|p| p.ends_with("mid.rs")), "{paths:?}");
        assert!(!paths.iter().any(|p| p.ends_with("later.rs")), "{paths:?}");
        assert_eq!(env.blast.status, "ok", "{stdout}");
        assert!(
            env.affected_symbols
                .iter()
                .any(|s| s.contains("mid_only_fn")),
            "expected mid_only_fn in {:?}",
            env.affected_symbols
        );
        assert!(
            !env.affected_symbols
                .iter()
                .any(|s| s.contains("later_only_fn")),
            "later.rs must not contribute symbols: {:?}",
            env.affected_symbols
        );
    }

    #[test]
    fn review_truncation_flags_emit_when_capped() {
        let (tmp, layout, work, config) = harness();
        let mut reqs = Vec::new();
        for i in 0..9 {
            let p = tmp.path().join(format!("req{i}.md"));
            fs::write(&p, format!("requirement {i}\n")).unwrap();
            reqs.push(p.to_string_lossy().into_owned());
        }
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                requirements: reqs,
                id: None,
                timeout: None,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        assert!(stdout.contains("requirementsFilesTruncated"), "{stdout}");
        let env = parse_env(&stdout);
        assert!(env.requirements_files_truncated);
        assert!(env.promised_requirements.items.len() <= 8);

        let quiet = ReviewEnvelope {
            schema_version: 1,
            kind: "review".into(),
            analysis_mode: "range".into(),
            range: "HEAD~1...HEAD".into(),
            base_ref: "HEAD~1".into(),
            head_ref: "HEAD".into(),
            files_changed: vec![],
            files_changed_truncated: false,
            blast: ReviewBlast {
                status: "unavailable".into(),
                files_scanned: 0,
                files_total: 0,
                files_capped: false,
                nodes: 0,
                edges: 0,
                reason: None,
                honesty_notes: Vec::new(),
            },
            affected_symbols: vec![],
            tests: ReviewTests {
                status: "unavailable".into(),
                exercising: vec![],
                untested: vec![],
                notes: None,
            },
            contracts: ReviewContracts {
                status: "unavailable".into(),
                items: vec![],
                truncated: false,
            },
            promised_requirements: ReviewRequirements {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            requirements_files_truncated: false,
            files_intended: None,
            files_unexpected: None,
            files_intended_truncated: false,
            files_unexpected_truncated: false,
            prior_decisions: vec![],
            prior_decisions_truncated: false,
            prior_decisions_rank: None,
            prior_decisions_omitted: None,
            prior_decisions_partial: false,
            prior_decisions_mentions_omitted: None,
            implementation_claims: vec![],
            implementation_claims_truncated: false,
            implementation_claims_rank: None,
            implementation_claims_omitted: None,
            implementation_claims_partial: false,
            implementation_claims_mentions_omitted: None,
            unresolved_findings: ReviewFindings {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            ci_evidence: ReviewCiEvidence {
                status: "unavailable".into(),
                ..ReviewCiEvidence::default()
            },
            coordinated: None,
            completeness: None,
        };
        let omitted = serde_json::to_string(&quiet).expect("json");
        assert!(
            !omitted.contains("Truncated"),
            "false *Truncated must omit: {omitted}"
        );
    }

    #[test]
    fn review_timeout_bounds_walk() {
        let mut env = ReviewEnvelope {
            schema_version: 1,
            kind: "review".into(),
            analysis_mode: "range".into(),
            range: "HEAD~1...HEAD".into(),
            base_ref: "HEAD~1".into(),
            head_ref: "HEAD".into(),
            files_changed: vec![],
            files_changed_truncated: false,
            blast: ReviewBlast {
                status: "ok".into(),
                files_scanned: 1,
                files_total: 1,
                files_capped: false,
                nodes: 0,
                edges: 0,
                reason: Some("history walk stopped (budget)".into()),
                honesty_notes: Vec::new(),
            },
            affected_symbols: vec![],
            tests: ReviewTests {
                status: "unavailable".into(),
                exercising: vec![],
                untested: vec![],
                notes: None,
            },
            contracts: ReviewContracts {
                status: "unavailable".into(),
                items: vec![],
                truncated: false,
            },
            promised_requirements: ReviewRequirements {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            requirements_files_truncated: false,
            files_intended: None,
            files_unexpected: None,
            files_intended_truncated: false,
            files_unexpected_truncated: false,
            prior_decisions: vec![],
            prior_decisions_truncated: false,
            prior_decisions_rank: None,
            prior_decisions_omitted: None,
            prior_decisions_partial: false,
            prior_decisions_mentions_omitted: None,
            implementation_claims: vec![],
            implementation_claims_truncated: false,
            implementation_claims_rank: None,
            implementation_claims_omitted: None,
            implementation_claims_partial: false,
            implementation_claims_mentions_omitted: None,
            unresolved_findings: ReviewFindings {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            ci_evidence: ReviewCiEvidence {
                status: "unavailable".into(),
                ..ReviewCiEvidence::default()
            },
            coordinated: None,
            completeness: None,
        };
        env.blast.reason = Some("history walk stopped (budget)".into());
        let json = serde_json::to_value(&env).expect("json");
        assert_eq!(json["kind"], "review");
        assert_eq!(json["schemaVersion"], 1);
        assert!(
            json["blast"]["reason"]
                .as_str()
                .unwrap_or("")
                .contains("budget"),
            "{json}"
        );
        assert!(
            json.get("completeness").is_none(),
            "complete review envelope omits completeness: {json}"
        );

        env.completeness = Some(completeness_for_overall(
            CompletenessStop::Budget,
            Some(25),
            "federated",
        ));
        env.blast.reason = Some(blast_reason_for(env.completeness.as_ref().expect("c")));
        let overall = serde_json::to_value(&env).expect("json");
        assert_eq!(overall["completeness"]["scope"], "overall");
        assert_eq!(overall["completeness"]["stage"], "federated");
        assert_eq!(overall["completeness"]["stop"], "budget");
        assert!(
            overall["blast"]["reason"]
                .as_str()
                .unwrap_or("")
                .contains("overall analysis stopped"),
            "{overall}"
        );
    }

    struct Seed {
        tx_id: String,
        entity: String,
        entity_normalized: String,
        summary: String,
        reason: String,
        committed_at: String,
        changed: Vec<String>,
    }

    fn row(
        tx: &str,
        entity: &str,
        normalized: &str,
        summary: &str,
        reason: &str,
        at: &str,
        changed: &[&str],
    ) -> Seed {
        Seed {
            tx_id: tx.to_string(),
            entity: entity.to_string(),
            entity_normalized: normalized.to_string(),
            summary: summary.to_string(),
            reason: reason.to_string(),
            committed_at: at.to_string(),
            changed: changed.iter().map(|p| (*p).to_string()).collect(),
        }
    }

    fn file(path: &str, old: Option<&str>) -> ReviewFileChange {
        ReviewFileChange {
            path: path.to_string(),
            change_type: "modified".to_string(),
            old_path: old.map(str::to_string),
        }
    }

    fn overlap_repo() -> (tempfile::TempDir, Layout, PathBuf, Config, StorageManager) {
        let (tmp, layout, work, config) = harness_with_storage();
        let storage = StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path())
            .expect("reopen ledger.db");
        (tmp, layout, work, config, storage)
    }

    fn insert_rows(storage: &mut StorageManager, rows: &[Seed]) {
        let conn = storage.get_connection_mut();
        for row in rows {
            let snapshot_id: Option<i64> = if row.changed.is_empty() {
                None
            } else {
                conn.execute(
                    "INSERT INTO snapshots (timestamp, head_hash, branch_name, is_clean, packet_json) VALUES (?1, NULL, NULL, 1, '{}')",
                    rusqlite::params![row.committed_at],
                )
                .unwrap();
                let id = conn.last_insert_rowid();
                for path in &row.changed {
                    conn.execute(
                        "INSERT INTO changed_files (snapshot_id, path, status, is_staged) VALUES (?1, ?2, 'MODIFIED', 1)",
                        rusqlite::params![id, path],
                    )
                    .unwrap();
                }
                Some(id)
            };
            conn.execute(
                "INSERT INTO transactions (tx_id, status, category, entity, entity_normalized, session_id, source, started_at, snapshot_id) VALUES (?1, 'COMMITTED', 'FEATURE', ?2, ?3, 'test', 'LOCAL', ?4, ?5)",
                rusqlite::params![
                    row.tx_id,
                    row.entity,
                    row.entity_normalized,
                    row.committed_at,
                    snapshot_id
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO ledger_entries (tx_id, category, entry_type, entity, entity_normalized, change_type, summary, reason, is_breaking, committed_at, origin, author, observed, prev_hash) VALUES (?1, 'FEATURE', 'IMPLEMENTATION', ?2, ?3, 'MODIFY', ?4, ?5, 0, ?6, 'LOCAL', 'test', 0, NULL)",
                rusqlite::params![
                    row.tx_id,
                    row.entity,
                    row.entity_normalized,
                    row.summary,
                    row.reason,
                    row.committed_at
                ],
            )
            .unwrap();
        }
    }

    fn quiet_with(result: &OverlapResult) -> ReviewEnvelope {
        ReviewEnvelope {
            schema_version: 1,
            kind: "review".into(),
            analysis_mode: "range".into(),
            range: "HEAD~1..HEAD".into(),
            base_ref: "HEAD~1".into(),
            head_ref: "HEAD".into(),
            files_changed: vec![],
            files_changed_truncated: false,
            blast: ReviewBlast {
                status: "unavailable".into(),
                files_scanned: 0,
                files_total: 0,
                files_capped: false,
                nodes: 0,
                edges: 0,
                reason: None,
                honesty_notes: Vec::new(),
            },
            affected_symbols: vec![],
            tests: ReviewTests {
                status: "unavailable".into(),
                exercising: vec![],
                untested: vec![],
                notes: None,
            },
            contracts: ReviewContracts {
                status: "unavailable".into(),
                items: vec![],
                truncated: false,
            },
            promised_requirements: ReviewRequirements {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            requirements_files_truncated: false,
            files_intended: None,
            files_unexpected: None,
            files_intended_truncated: false,
            files_unexpected_truncated: false,
            prior_decisions: result.items.clone(),
            prior_decisions_truncated: result.truncated,
            prior_decisions_rank: result.rank.clone(),
            prior_decisions_omitted: result.omitted,
            prior_decisions_partial: result.partial,
            prior_decisions_mentions_omitted: result.mentions_omitted,
            implementation_claims: result.items.clone(),
            implementation_claims_truncated: result.truncated,
            implementation_claims_rank: result.rank.clone(),
            implementation_claims_omitted: result.omitted,
            implementation_claims_partial: result.partial,
            implementation_claims_mentions_omitted: result.mentions_omitted,
            unresolved_findings: ReviewFindings {
                status: "none".into(),
                items: vec![],
                truncated: false,
            },
            ci_evidence: ReviewCiEvidence {
                status: "unavailable".into(),
                ..ReviewCiEvidence::default()
            },
            coordinated: None,
            completeness: None,
        }
    }

    fn rank_json(
        storage: &StorageManager,
        files: &[ReviewFileChange],
        include_mentions: bool,
    ) -> (OverlapResult, serde_json::Value) {
        let result = search_ledger_overlap(storage, files, include_mentions);
        let json = serde_json::to_value(quiet_with(&result)).unwrap();
        (result, json)
    }

    fn assert_arrays_match(json: &serde_json::Value) {
        assert_eq!(json["priorDecisions"], json["implementationClaims"]);
        assert_eq!(
            json["priorDecisionsTruncated"],
            json["implementationClaimsTruncated"]
        );
        assert_eq!(
            json.get("priorDecisionsRank"),
            json.get("implementationClaimsRank")
        );
        assert_eq!(
            json.get("priorDecisionsOmitted"),
            json.get("implementationClaimsOmitted")
        );
        assert_eq!(
            json.get("priorDecisionsPartial"),
            json.get("implementationClaimsPartial")
        );
        assert_eq!(
            json.get("priorDecisionsMentionsOmitted"),
            json.get("implementationClaimsMentionsOmitted")
        );
    }

    fn assert_short_rows(json: &serde_json::Value) {
        for row in json["priorDecisions"].as_array().unwrap() {
            assert!(row.get("reason").is_none(), "{row}");
            assert!(row.get("signature").is_none(), "{row}");
            assert!(row.get("publicKey").is_none(), "{row}");
            assert!(row.get("risk").is_none(), "{row}");
            assert!(row.get("author").is_none(), "{row}");
            assert!(row.get("prevHash").is_none(), "{row}");
        }
    }

    fn ids_of(json: &serde_json::Value) -> Vec<String> {
        json["priorDecisions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["txId"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn review_path_overlap_ranks_code_before_changelog() {
        let (tmp, layout, work, config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-code",
                    "src/exec/grouped.rs",
                    "src/exec/grouped.rs",
                    "Grouped first line\nreason body that must stay off the row",
                    "SECRET-REASON",
                    "2026-01-01T00:00:00Z",
                    &["src/exec/grouped.rs"],
                ),
                row(
                    "tx-log",
                    "CHANGELOG.md",
                    "CHANGELOG.md",
                    "Changelog only\nmore",
                    "ALSO-SECRET",
                    "2026-08-01T00:00:00Z",
                    &["CHANGELOG.md"],
                ),
                row(
                    "tx-other",
                    "docs/release.md",
                    "docs/release.md",
                    "unrelated release",
                    "NOPE",
                    "2026-09-01T00:00:00Z",
                    &["docs/release.md"],
                ),
            ],
        );
        let files = vec![
            file("src/exec/grouped.rs", None),
            file("src/output/table.rs", None),
            file("CHANGELOG.md", None),
        ];
        let (first, json) = rank_json(&storage, &files, false);
        let again =
            serde_json::to_vec(&search_ledger_overlap(&storage, &files, false).items).unwrap();
        assert_eq!(serde_json::to_vec(&first.items).unwrap(), again);
        assert_arrays_match(&json);
        assert_short_rows(&json);
        assert_eq!(
            ids_of(&json),
            vec!["tx-code".to_string(), "tx-log".to_string()]
        );
        assert_eq!(json["priorDecisions"][0]["summary"], "Grouped first line");
        assert_eq!(json["priorDecisions"][0]["category"], "FEATURE");
        assert_eq!(
            json["priorDecisions"][0]["committedAt"],
            "2026-01-01T00:00:00Z"
        );
        assert_eq!(json["priorDecisionsRank"], "substantive-path-overlap");
        assert!(json.get("priorDecisionsPartial").is_none(), "{json}");
        assert!(json.get("priorDecisionsOmitted").is_none(), "{json}");
        assert!(!json.to_string().contains("SECRET-REASON"));
        storage
            .get_connection()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(storage);
        fs::create_dir_all(work.join("src/exec")).unwrap();
        fs::create_dir_all(work.join("src/output")).unwrap();
        fs::write(work.join("src/exec/grouped.rs"), "fn grouped() {}\n").unwrap();
        fs::write(work.join("src/output/table.rs"), "fn table() {}\n").unwrap();
        fs::write(work.join("CHANGELOG.md"), "# log\n").unwrap();
        assert!(
            git(
                &work,
                &[
                    "add",
                    "src/exec/grouped.rs",
                    "src/output/table.rs",
                    "CHANGELOG.md"
                ]
            )
            .status
            .success()
        );
        assert!(git(&work, &["commit", "-m", "keys"]).status.success());
        let (result, stdout) = run(
            &layout,
            &work,
            &config,
            ReviewOpts {
                range: "HEAD~1..HEAD".to_string(),
                json: true,
                ..Default::default()
            },
        );
        assert!(result.is_ok(), "{result:?}\n{stdout}");
        let env = parse_env(&stdout);
        let live = serde_json::to_value(&env).unwrap();
        assert_arrays_match(&live);
        assert_eq!(
            ids_of(&live),
            vec!["tx-code".to_string(), "tx-log".to_string()]
        );
        assert!(live.get("priorDecisionsPartial").is_none(), "{live}");
        drop(tmp);
    }

    #[test]
    fn review_path_overlap_rejects_prefix_and_keeps_old_path() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-extra",
                    "src/exec/grouped_extra.rs",
                    "src/exec/grouped_extra.rs",
                    "extra",
                    "no",
                    "2026-04-01T00:00:00Z",
                    &["src/exec/grouped_extra.rs"],
                ),
                row(
                    "tx-prefix",
                    "src/exec/grouped",
                    "src/exec/grouped",
                    "prefix entity",
                    "no",
                    "2026-04-02T00:00:00Z",
                    &[],
                ),
                row(
                    "tx-slash",
                    "src/output/table.rs",
                    "src/output/table.rs",
                    "backslash stored",
                    "no",
                    "2026-04-03T00:00:00Z",
                    &["src\\output\\table.rs"],
                ),
                row(
                    "tx-old",
                    "src/output/old_table.rs",
                    "src/output/old_table.rs",
                    "old path",
                    "no",
                    "2026-04-04T00:00:00Z",
                    &["src/output/old_table.rs"],
                ),
            ],
        );
        let files = vec![
            file("src/exec/grouped.rs", Some("src/output/old_table.rs")),
            file("src/output/table.rs", None),
        ];
        let (_result, json) = rank_json(&storage, &files, false);
        assert_eq!(
            ids_of(&json),
            vec!["tx-old".to_string(), "tx-slash".to_string()]
        );
        assert_eq!(
            json["priorDecisions"][0]["overlappingPaths"],
            serde_json::json!(["src/output/old_table.rs"])
        );
        assert_eq!(
            json["priorDecisions"][1]["overlappingPaths"],
            serde_json::json!(["src/output/table.rs"])
        );
    }

    #[test]
    fn review_path_overlap_entity_exact_without_changed_file() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-entity",
                    "src/output/table.rs",
                    "src/output/table.rs",
                    "entity hit",
                    "SECRET-REASON",
                    "2026-03-01T00:00:00Z",
                    &[],
                ),
                row(
                    "tx-short",
                    "src/output/table",
                    "src/output/table",
                    "short entity",
                    "no",
                    "2026-03-02T00:00:00Z",
                    &[],
                ),
                row(
                    "tx-case",
                    "src/Output/table.rs",
                    "src/output/table.rs",
                    "case only on normalized",
                    "no",
                    "2026-03-03T00:00:00Z",
                    &[],
                ),
            ],
        );
        let files = vec![file("src/output/table.rs", None)];
        let (_result, json) = rank_json(&storage, &files, false);
        assert_eq!(ids_of(&json), vec!["tx-entity".to_string()]);
        assert_eq!(
            json["priorDecisions"][0]["overlappingPaths"],
            serde_json::json!(["src/output/table.rs"])
        );
        assert!(!json.to_string().contains("SECRET-REASON"));
    }

    #[test]
    fn review_path_overlap_stored_dot_slash_matches_stripped_key() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-dot",
                    "notes/dot.rs",
                    "notes/dot.rs",
                    "dot slash",
                    "no",
                    "2026-02-01T00:00:00Z",
                    &["./src/output/table.rs"],
                ),
                row(
                    "tx-trail",
                    "src/output/table.rs",
                    "src/output/table.rs",
                    "no trailing slash stored",
                    "no",
                    "2026-02-02T00:00:00Z",
                    &["src/output/table.rs"],
                ),
            ],
        );
        let (_dot, dot_json) = rank_json(&storage, &[file("./src/output/table.rs", None)], false);
        assert_eq!(
            ids_of(&dot_json),
            vec!["tx-trail".to_string(), "tx-dot".to_string()]
        );
        assert_eq!(
            dot_json["priorDecisions"][0]["overlappingPaths"],
            serde_json::json!(["src/output/table.rs"])
        );
        assert_eq!(
            dot_json["priorDecisions"][1]["overlappingPaths"],
            serde_json::json!(["src/output/table.rs"])
        );
        let (_trail, trail_json) =
            rank_json(&storage, &[file("src/output/table.rs/", None)], false);
        assert!(ids_of(&trail_json).is_empty(), "{trail_json}");
    }

    #[test]
    fn review_path_overlap_entity_stored_dot_slash_matches_stripped_key() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-dot",
                    "./src/foo.rs",
                    "src/foo.rs",
                    "dot entity",
                    "SECRET-REASON",
                    "2026-02-01T00:00:00Z",
                    &[],
                ),
                row(
                    "tx-norm-only",
                    "notes/other.rs",
                    "./src/foo.rs",
                    "normalized only",
                    "no",
                    "2026-02-02T00:00:00Z",
                    &[],
                ),
                row(
                    "tx-extra",
                    "./src/foo.rs.extra",
                    "./src/foo.rs.extra",
                    "prefix entity",
                    "no",
                    "2026-02-03T00:00:00Z",
                    &[],
                ),
            ],
        );
        let (_result, json) = rank_json(&storage, &[file("./src/foo.rs", None)], false);
        assert_eq!(ids_of(&json), vec!["tx-dot".to_string()]);
        assert_eq!(
            json["priorDecisions"][0]["overlappingPaths"],
            serde_json::json!(["src/foo.rs"])
        );
        assert!(json["priorDecisions"][0].get("mentionOnly").is_none());
        assert!(!json.to_string().contains("SECRET-REASON"));
    }

    #[test]
    fn review_path_overlap_total_count_breaks_substantive_tie() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        let at = "2026-05-01T00:00:00Z";
        insert_rows(
            &mut storage,
            &[
                row(
                    "aaa",
                    "src/exec/grouped.rs",
                    "src/exec/grouped.rs",
                    "total two",
                    "no",
                    at,
                    &["src/exec/grouped.rs", "CHANGELOG.md"],
                ),
                row(
                    "zzz",
                    "src/exec/grouped.rs",
                    "src/exec/grouped.rs",
                    "total one",
                    "no",
                    at,
                    &["src/exec/grouped.rs"],
                ),
            ],
        );
        let files = vec![
            file("src/exec/grouped.rs", None),
            file("CHANGELOG.md", None),
        ];
        let (_result, json) = rank_json(&storage, &files, false);
        assert_eq!(ids_of(&json), vec!["aaa".to_string(), "zzz".to_string()]);
    }

    #[test]
    fn review_path_overlap_cap_reports_omitted() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        let mut rows = Vec::new();
        for n in 1..=11 {
            rows.push(row(
                &format!("tx-{n:02}"),
                "src/exec/grouped.rs",
                "src/exec/grouped.rs",
                "substantive",
                "no",
                &format!("2026-01-{n:02}T00:00:00Z"),
                &["src/exec/grouped.rs"],
            ));
        }
        insert_rows(&mut storage, &rows);
        let (_result, json) = rank_json(&storage, &[file("src/exec/grouped.rs", None)], false);
        let ids = ids_of(&json);
        assert_eq!(ids.len(), 10);
        assert_eq!(ids[0], "tx-11");
        assert_eq!(ids[9], "tx-02");
        assert!(!ids.iter().any(|id| id == "tx-01"));
        assert_eq!(json["priorDecisionsOmitted"], 1);
        assert_eq!(json["priorDecisionsTruncated"], true);
        assert_eq!(json["priorDecisionsRank"], "substantive-path-overlap");
        assert!(json.get("priorDecisionsPartial").is_none(), "{json}");
        assert_arrays_match(&json);
    }

    #[test]
    fn review_path_overlap_summary_cuts_on_scalar_values() {
        let kept = "a".repeat(200);
        let mut cut = kept.clone();
        cut.push('你');
        assert_eq!(decision_summary(&kept), kept);
        assert_eq!(decision_summary(&cut), format!("{kept}..."));
        assert!(!decision_summary(&cut).contains('你'));
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[row(
                "tx-long",
                "src/exec/grouped.rs",
                "src/exec/grouped.rs",
                &cut,
                "no",
                "2026-01-01T00:00:00Z",
                &["src/exec/grouped.rs"],
            )],
        );
        let (_result, json) = rank_json(&storage, &[file("src/exec/grouped.rs", None)], false);
        assert_eq!(json["priorDecisions"][0]["summary"], format!("{kept}..."));
    }

    #[test]
    fn review_include_mentions_appends_after_path_hits() {
        let cli = parse_cli(&["review", "--include-mentions", "HEAD~1..HEAD"]).unwrap();
        match cli.command {
            crate::cli::args::Commands::Review(args) => assert!(args.include_mentions),
            other => panic!("review command, got {other:?}"),
        }
        let off = parse_cli(&["review", "HEAD~1..HEAD"]).unwrap();
        match off.command {
            crate::cli::args::Commands::Review(args) => assert!(!args.include_mentions),
            other => panic!("review command, got {other:?}"),
        }

        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        let repeated = "grouped ".repeat(30);
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-path",
                    "src/exec/grouped.rs",
                    "src/exec/grouped.rs",
                    "path hit",
                    "no",
                    "2026-03-01T00:00:00Z",
                    &["src/exec/grouped.rs"],
                ),
                row(
                    "tx-old",
                    "notes/old.md",
                    "notes/old.md",
                    &repeated,
                    "no",
                    "2026-01-01T00:00:00Z",
                    &["notes/old.md"],
                ),
                row(
                    "tx-new",
                    "notes/new.md",
                    "notes/new.md",
                    "grouped",
                    "no",
                    "2026-06-01T00:00:00Z",
                    &["notes/new.md"],
                ),
            ],
        );
        let files = [file("src/exec/grouped.rs", None)];
        let (_off_result, off_json) = rank_json(&storage, &files, false);
        assert_eq!(ids_of(&off_json), vec!["tx-path".to_string()]);
        assert!(off_json.get("priorDecisionsMentionsOmitted").is_none());
        let (_on_result, on_json) = rank_json(&storage, &files, true);
        assert_eq!(
            ids_of(&on_json),
            vec![
                "tx-path".to_string(),
                "tx-new".to_string(),
                "tx-old".to_string()
            ]
        );
        assert_eq!(on_json["priorDecisions"][1]["mentionOnly"], true);
        assert_eq!(on_json["priorDecisions"][2]["mentionOnly"], true);
        assert!(
            on_json["priorDecisions"][1]
                .get("overlappingPaths")
                .is_none()
        );
        assert!(on_json["priorDecisions"][0].get("mentionOnly").is_none());

        let mut filled = Vec::new();
        for n in 1..=10 {
            filled.push(row(
                &format!("cap-{n:02}"),
                "src/exec/grouped.rs",
                "src/exec/grouped.rs",
                "path",
                "no",
                &format!("2026-07-{n:02}T00:00:00Z"),
                &["src/exec/grouped.rs"],
            ));
        }
        filled.push(row(
            "mention-one",
            "notes/only.md",
            "notes/only.md",
            "grouped",
            "no",
            "2026-08-01T00:00:00Z",
            &["notes/only.md"],
        ));
        let (_cap_tmp, _l, _w, _c, mut cap_storage) = overlap_repo();
        insert_rows(&mut cap_storage, &filled);
        let (_cap, cap_json) = rank_json(&cap_storage, &files, true);
        assert_eq!(ids_of(&cap_json).len(), 10);
        assert!(ids_of(&cap_json).iter().all(|id| id.starts_with("cap-")));
        assert_eq!(cap_json["priorDecisionsMentionsOmitted"], 1);
        assert!(
            cap_json.get("priorDecisionsOmitted").is_none(),
            "{cap_json}"
        );
        assert_eq!(cap_json["priorDecisionsTruncated"], true);
        assert!(
            cap_json["priorDecisions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row.get("mentionOnly").is_none())
        );
    }

    #[test]
    fn review_include_mentions_omitted_counts_are_separate() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        let mut rows = Vec::new();
        for n in 1..=12 {
            rows.push(row(
                &format!("path-{n:02}"),
                "src/exec/grouped.rs",
                "src/exec/grouped.rs",
                "path",
                "no",
                &format!("2026-01-{n:02}T00:00:00Z"),
                &["src/exec/grouped.rs"],
            ));
        }
        for n in 1..=3 {
            rows.push(row(
                &format!("mention-{n}"),
                &format!("notes/m{n}.md"),
                &format!("notes/m{n}.md"),
                "grouped",
                "no",
                &format!("2026-03-0{n}T00:00:00Z"),
                &[&format!("notes/m{n}.md")],
            ));
        }
        insert_rows(&mut storage, &rows);
        let (_result, json) = rank_json(&storage, &[file("src/exec/grouped.rs", None)], true);
        assert_eq!(ids_of(&json).len(), 10);
        assert_eq!(json["priorDecisionsOmitted"], 2);
        assert_eq!(json["priorDecisionsMentionsOmitted"], 3);
        assert!(
            json["priorDecisions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row.get("mentionOnly").is_none()),
            "{json}"
        );
        assert_arrays_match(&json);
    }

    #[test]
    fn review_include_mentions_old_path_stem_fills_remaining_slot() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-path",
                    "src/alpha.rs",
                    "src/alpha.rs",
                    "path hit",
                    "no",
                    "2026-01-01T00:00:00Z",
                    &["src/alpha.rs"],
                ),
                row(
                    "tx-old",
                    "notes/old.md",
                    "notes/old.md",
                    "zzzold",
                    "no",
                    "2026-06-01T00:00:00Z",
                    &["notes/old.md"],
                ),
            ],
        );
        let files = [
            file("src/alpha.rs", Some("lib/alpha.rs")),
            file("src/bravo.rs", Some("src/zzzold.rs")),
        ];
        let (_off, off_json) = rank_json(&storage, &files, false);
        assert_eq!(ids_of(&off_json), vec!["tx-path".to_string()]);
        let (_on, on_json) = rank_json(&storage, &files, true);
        assert_eq!(
            ids_of(&on_json),
            vec!["tx-path".to_string(), "tx-old".to_string()]
        );
        assert_eq!(on_json["priorDecisions"][1]["mentionOnly"], true);
        assert!(
            on_json["priorDecisions"][1]
                .get("overlappingPaths")
                .is_none()
        );
        assert!(on_json["priorDecisions"][0].get("mentionOnly").is_none());
    }

    #[test]
    fn review_include_mentions_path_stems_fill_cap_before_old_path() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[
                row(
                    "tx-charlie",
                    "notes/charlie.md",
                    "notes/charlie.md",
                    "charlie",
                    "no",
                    "2026-03-01T00:00:00Z",
                    &["notes/charlie.md"],
                ),
                row(
                    "tx-aaa",
                    "notes/aaa.md",
                    "notes/aaa.md",
                    "aaaold",
                    "no",
                    "2026-04-01T00:00:00Z",
                    &["notes/aaa.md"],
                ),
                row(
                    "tx-delta",
                    "notes/delta.md",
                    "notes/delta.md",
                    "delta",
                    "no",
                    "2026-05-01T00:00:00Z",
                    &["notes/delta.md"],
                ),
            ],
        );
        let files = [
            file("src/alpha.rs", None),
            file("src/bravo.rs", None),
            file("src/charlie.rs", None),
            file("src/delta.rs", Some("src/aaaold.rs")),
        ];
        let (_result, json) = rank_json(&storage, &files, true);
        assert_eq!(ids_of(&json), vec!["tx-charlie".to_string()]);
    }

    #[test]
    fn review_path_overlap_partial_is_not_empty_success() {
        let (_tmp, _layout, _work, _config, mut storage) = overlap_repo();
        insert_rows(
            &mut storage,
            &[row(
                "tx-entity",
                "src/output/table.rs",
                "src/output/table.rs",
                "kept entity",
                "SECRET-REASON",
                "2026-01-01T00:00:00Z",
                &[],
            )],
        );
        storage
            .get_connection_mut()
            .execute_batch("DROP TABLE changed_files;")
            .unwrap();
        let (result, json) = rank_json(&storage, &[file("src/output/table.rs", None)], false);
        assert!(result.partial);
        assert_eq!(json["priorDecisionsRank"], "substantive-path-overlap");
        assert_eq!(json["priorDecisionsPartial"], true);
        assert_eq!(ids_of(&json), vec!["tx-entity".to_string()]);
        assert!(!json.to_string().contains("SECRET-REASON"));
        assert!(json.get("completeness").is_none());
        assert_arrays_match(&json);
    }

    #[test]
    fn review_history_row_has_no_invented_step() {
        let item = ReviewCiItem::VerifyHistory {
            timestamp: "2026-09-09T00:00:00Z".to_string(),
            passed: false,
            duration_secs: 4,
            tx_id: Some("tx-hist".to_string()),
            head: Some("abc".to_string()),
            coverage: None,
        };
        let json = serde_json::to_value(&item).unwrap();
        assert!(json.get("step").is_none(), "{json}");
        assert!(json.get("failingStep").is_none(), "{json}");
        assert_eq!(json["kind"], "verifyHistory");
    }
}
