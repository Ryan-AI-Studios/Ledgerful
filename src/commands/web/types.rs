//! Shared web DTOs and helpers used by both `server` and `api` modules.

#![allow(dead_code)]

use crate::commands::web::git_meta::lookup_git_meta;
use crate::impact::packet::Hotspot;
use crate::ledger::types::LedgerEntry;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[cfg(any(test, feature = "openapi", feature = "web"))]
use utoipa::{IntoParams, ToSchema};

#[derive(Debug, serde::Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub(crate) struct UserSession {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) email: String,
    pub(crate) role: String,
}

/// Request body for `POST /api/session/exchange` (track 0090).
///
/// Carries the single-use handoff code from the browser fragment (`#c=…`).
/// Never place this code (or the returned session token) in a URL query string.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct SessionExchangeRequest {
    /// 256-bit hex handoff code minted by `ledgerful web start --open`.
    pub(crate) code: String,
}

/// Response body for a successful `POST /api/session/exchange`.
///
/// Returns the long-lived session bearer token for in-memory SPA use.
/// The handoff code is consumed on success and cannot be reused.
#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct SessionExchangeResponse {
    /// Session bearer token (same value as `Authorization: Bearer …`).
    pub(crate) token: String,
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct SnapshotResponse {
    pub(crate) project_id: String,
    pub(crate) overall_risk: String,
    pub(crate) pending_transactions: usize,
    pub(crate) unaudited_drift: usize,
    pub(crate) indexed_documents: usize,
    pub(crate) graph_nodes: usize,
    pub(crate) graph_edges: usize,
    pub(crate) last_audit: Option<String>,
    pub(crate) top_hotspots: Vec<HotspotResponse>,
    pub(crate) recent_changes: Vec<ChangeResponse>,
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct StatusResponse {
    pub(crate) index_ready: bool,
    pub(crate) graph_ready: bool,
    pub(crate) pending_transactions: usize,
    pub(crate) unaudited_drift: usize,
    pub(crate) embedding_model_reachable: bool,
    pub(crate) completion_model_reachable: bool,
    /// `true` when the repo was created by `ledgerful demo` (DEMO_MARKER
    /// present). The dashboard renders a DEMO banner so synthetic repos
    /// self-identify in the UI. Additive; non-demo repos serialize `false`.
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) is_demo: bool,
    pub(crate) answers: AnswersStatus,
    pub(crate) embedding_state: EmbeddingState,
}

/// What answers `ledgerful ask` for this project on this computer.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct AnswersStatus {
    pub(crate) state: AnswersState,
    /// The service, or the services in the order they are asked. Absent for the
    /// local server and when nothing answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    /// `true` when `state` is `cloud` and its key or settings are missing.
    pub(crate) key_missing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum AnswersState {
    // Switched off for this computer.
    Off,
    // No local server and no key.
    NotSet,
    // The local server; `completion_model_reachable` says whether it listens.
    Local,
    // One cloud service. It is not contacted for this answer.
    Cloud,
    // Several services, one after the other.
    Listed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum EmbeddingState {
    NotSet,
    Reachable,
    Unreachable,
}

fn is_false(v: &bool) -> bool {
    !v
}

/// Narrow daemon status event pushed over `GET /api/events` (SSE).
///
/// Drift counts + readiness only — deliberately excludes `model_reachable`
/// probes and `is_demo` (constant for a daemon session). See track 0085.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonEvent {
    pub pending_transactions: usize,
    pub unaudited_drift: usize,
    /// False when `ledger.db` exists but could not be opened or counted, so the
    /// two counts above are placeholders rather than a clean result.
    pub counts_known: bool,
    pub index_ready: bool,
    pub graph_ready: bool,
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct ProjectResponse {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) status: String,
    pub(crate) last_scan_at: Option<String>,
    pub(crate) health_score: u8,
    /// TA31 R1: per-sibling validation warnings (e.g. an empty ledger
    /// `entity`). Always present (empty for the local/root project and
    /// for fully-valid siblings) so the frontend can render a "needs
    /// attention" badge without an `Option` round-trip. This is
    /// additive/non-breaking relative to the pre-TA31 DTO shape.
    pub(crate) validation_warnings: Vec<String>,
    #[serde(rename = "changeEvidence", skip_serializing_if = "Option::is_none")]
    pub(crate) change_evidence: Option<ChangeEvidenceCapability>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChangeEvidenceCapability {
    pub(crate) schema_version: u8,
    pub(crate) status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repo_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) display_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub(crate) struct EvidenceKey {
    pub(crate) repo_scope: String,
    pub(crate) head: String,
    pub(crate) base: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct ChangesListResponse {
    #[serde(flatten)]
    pub(crate) change: ChangeResponse,
    #[serde(rename = "evidenceKey", skip_serializing_if = "Option::is_none")]
    pub(crate) evidence_key: Option<EvidenceKey>,
}

/// `SyncStatusResponse` DTO — local M0 sync state.
///
/// Deliberately **not** gated on `#[cfg(feature = "sync")]` so the OpenAPI
/// schema can document the route in all builds (schema/runtime consistency).
/// Only the sync-specific *logic* (reading `SyncState`
/// from the ledger DB) is feature-gated; the DTO and the route are always
/// present. When built without `sync`, the handler returns a clean
/// `501 Not Implemented` (see `sync_status_handler`).
#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct SyncStatusResponse {
    pub(crate) device_id: Option<String>,
    pub(crate) last_extract_at: Option<String>,
    pub(crate) last_apply_at: Option<String>,
    pub(crate) last_run_at: Option<String>,
}

/// TA31 R1 frontend-safety fallback: an empty `entity` (the bridge use
/// case — a federated ledger entry with no entity recorded) must not
/// render as blank/`undefined` in the dashboard. This is applied only
/// at JSON-serialization time in API DTOs; it does NOT change what is
/// stored in SQLite or in schema.json on disk.
pub(crate) fn display_entity(entity: &str) -> String {
    if entity.trim().is_empty() {
        "(uncategorized)".to_string()
    } else {
        entity.to_string()
    }
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct LedgerEntryResponse {
    pub(crate) id: i64,
    pub(crate) tx_id: String,
    pub(crate) category: String,
    pub(crate) entry_type: String,
    pub(crate) entity: String,
    pub(crate) entity_normalized: String,
    pub(crate) change_type: String,
    pub(crate) summary: String,
    pub(crate) reason: String,
    pub(crate) is_breaking: bool,
    pub(crate) committed_at: String,
    pub(crate) verification_status: Option<String>,
    pub(crate) verification_basis: Option<String>,
    pub(crate) outcome_notes: Option<String>,
    pub(crate) origin: String,
    pub(crate) trace_id: Option<String>,
    pub(crate) signature: Option<String>,
    pub(crate) public_key: Option<String>,
    pub(crate) risk: Option<String>,
    pub(crate) related_tickets: Option<String>,
    pub(crate) author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) risk_source: Option<String>,
}

impl From<LedgerEntry> for LedgerEntryResponse {
    fn from(entry: LedgerEntry) -> Self {
        let reason_kind =
            crate::ledger::reason::classify_reason_kind(&entry.reason).map(|s| s.to_string());
        let risk_source =
            crate::ledger::reason::classify_risk_source(entry.risk.as_deref(), entry.category)
                .map(|s| s.to_string());
        Self {
            id: entry.id,
            tx_id: entry.tx_id,
            category: entry.category.to_string(),
            entry_type: format!("{:?}", entry.entry_type),
            entity: display_entity(&entry.entity),
            entity_normalized: entry.entity_normalized,
            change_type: format!("{:?}", entry.change_type),
            summary: entry.summary,
            reason: entry.reason,
            is_breaking: entry.is_breaking,
            committed_at: entry.committed_at,
            verification_status: entry.verification_status.map(|s| format!("{:?}", s)),
            verification_basis: entry.verification_basis.map(|b| format!("{:?}", b)),
            outcome_notes: entry.outcome_notes,
            origin: entry.origin,
            trace_id: entry.trace_id,
            signature: entry.signature,
            public_key: entry.public_key,
            risk: entry.risk,
            related_tickets: entry.related_tickets,
            author: entry.author,
            reason_kind,
            risk_source,
        }
    }
}

/// Detail response for a single ledger transaction, including enriched fields.
#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct LedgerDetailResponse {
    #[serde(flatten)]
    pub(crate) base: LedgerEntryResponse,
    pub(crate) files: Vec<ChangedFileResponse>,
    pub(crate) hotspots_crossed: usize,
    pub(crate) tests_run: usize,
    pub(crate) flakes: usize,
    /// Bound `verification_runs` for this transaction. Empty means the query
    /// succeeded and no run is bound. It does not mean the ledger fields were cleared.
    pub(crate) bound_runs: Vec<BoundVerificationRun>,
    /// Snapshot of the newest bound run. Null when `bound_runs` is empty.
    pub(crate) bound_snapshot: Option<BoundSnapshot>,
}

/// One command row stored for a bound verification run.
#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct BoundVerificationCommand {
    pub(crate) command: String,
    pub(crate) exit_code: i64,
    pub(crate) duration_ms: i64,
}

/// One `verification_runs` row bound by `tx_id`. No `schemaVersion`.
#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct BoundVerificationRun {
    pub(crate) run_id: i64,
    pub(crate) run_timestamp: String,
    pub(crate) overall_pass: bool,
    pub(crate) stale: bool,
    /// `true` when the parsed plan is longer than its result list.
    /// `false` when `plan_json` is null or the step count equals the result count.
    /// `null` when `plan_json` does not parse, or the parsed plan has fewer steps than results.
    pub(crate) partial: Option<bool>,
    pub(crate) commands: Vec<BoundVerificationCommand>,
}

/// History head recorded for the newest bound run. Not the current git HEAD.
#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct BoundSnapshot {
    pub(crate) run_timestamp: String,
    pub(crate) head: Option<String>,
    /// `recorded` when `head` is a non-empty string. `unknown` otherwise.
    pub(crate) head_status: String,
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct ChangedFileResponse {
    pub(crate) path: String,
    /// `None` for pre-m48 legacy rows or binary files whose stats are
    /// unavailable.  Serialized as `null` so the frontend can distinguish
    /// "unknown" from a real zero.
    pub(crate) additions: Option<i64>,
    /// See `additions`.
    pub(crate) deletions: Option<i64>,
    /// `true` when the file was detected as binary by git numstat (`-\t-`).
    /// Lets the frontend render "binary" instead of the generic "—" used
    /// for pre-m48 legacy rows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) is_binary: bool,
}

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub(crate) struct LedgerListQuery {
    pub(crate) category: Option<String>,
    pub(crate) limit: Option<usize>,
    pub(crate) offset: Option<usize>,
}

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub(crate) struct LedgerSearchQuery {
    pub(crate) q: Option<String>,
    pub(crate) days: Option<u64>,
    pub(crate) limit: Option<usize>,
    pub(crate) offset: Option<usize>,
    pub(crate) include_rollback: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub(crate) struct ChangesQuery {
    pub(crate) days: Option<u64>,
    pub(crate) working_tree: Option<bool>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChangeResponse {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) status: String,
    pub(crate) summary: String,
    pub(crate) author: String,
    pub(crate) time_ago: String,
    pub(crate) file_count: usize,
    pub(crate) additions: usize,
    pub(crate) deletions: usize,
    pub(crate) risk: String,
}

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub(crate) struct HotspotsQueryParams {
    pub(crate) limit: Option<usize>,
    pub(crate) days: Option<u64>,
}

#[derive(Serialize, Debug, Clone)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub(crate) struct ConfigResponse {
    pub(crate) project: String,
    pub(crate) repo_path: String,
    pub(crate) ledger_path: String,
    pub(crate) graph_path: String,
    pub(crate) signing_key: String,
    pub(crate) llm_backend: String,
    pub(crate) polling_interval: String,
    pub(crate) telemetry: String,
    pub(crate) version: String,
}

/// Frontend-facing hotspot DTO decoupled from the internal `Hotspot` domain
/// struct. The internal struct (`intelligence::Hotspot`) is coupled to the
/// impact math module; this DTO gives the API a stable contract that the
/// frontend can rely on even if the internal struct changes.
///
/// Backward-compat fields (`displayScore`, `score`, `complexity`, `frequency`,
/// `centrality`) are included temporarily until the frontend PR merges. They
/// will be removed once the frontend consumes the new fields directly.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HotspotResponse {
    // Frontend-facing fields (the contract):
    pub id: String,
    pub file_path: String,
    /// `CRITICAL`, `HIGH`, `MEDIUM` or `LOW`, from `displayScore`, which is
    /// relative to the strongest file of the project. A file with `complexity`
    /// below 10 is at most `MEDIUM`, below 20 at most `HIGH`.
    pub risk_level: String,
    pub risk_score: f32,
    pub last_touched_at: Option<String>,
    pub contributor: Option<String>,
    pub change_count: u32,
    pub rank: usize,

    // Backward-compat fields (remove after frontend PR merges):
    pub display_score: f32,
    pub score: f32,
    pub complexity: i32,
    pub frequency: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub centrality: Option<usize>,
}

/// Derive a human-readable risk level from `display_score`.
///
/// `display_score` is `ln(1 + score * 1000)` (log scale, typically 0-5), so
/// the thresholds use the log scale, NOT a 0-100 percentage:
/// - `>= 4.0` → `"CRITICAL"` (≈ raw 0.054)
/// - `>= 3.0` → `"HIGH"` (≈ raw 0.020)
/// - `>= 2.0` → `"MEDIUM"` (≈ raw 0.0072)
/// - `< 2.0`  → `"LOW"`
pub fn risk_level_from_display_score(display_score: f32) -> String {
    if display_score >= 4.0 {
        "CRITICAL".to_string()
    } else if display_score >= 3.0 {
        "HIGH".to_string()
    } else if display_score >= 2.0 {
        "MEDIUM".to_string()
    } else {
        "LOW".to_string()
    }
}

/// The risk level of a hotspot: [`risk_level_from_display_score`], limited by
/// the file's own complexity, because the display score is only relative to the
/// strongest file of the project. Below 10 the level is at most `"MEDIUM"`,
/// below 20 at most `"HIGH"`.
pub fn risk_level_for_hotspot(display_score: f32, complexity: i32) -> String {
    let level = risk_level_from_display_score(display_score);
    if complexity < 10 && (level == "CRITICAL" || level == "HIGH") {
        "MEDIUM".to_string()
    } else if complexity < 20 && level == "CRITICAL" {
        "HIGH".to_string()
    } else {
        level
    }
}

/// Map internal `Hotspot` structs to `HotspotResponse` DTOs, enriching each
/// with git metadata (`last_touched_at`, `contributor`) from the provided map.
///
/// The input `hotspots` must already be sorted by `display_score` descending
/// (the order produced by `calculate_hotspots`). `rank` is the 1-based index.
/// `change_count` is `frequency.round().max(1.0) as u32` — floor at 1 so any
/// file in the hotspots list shows at least 1 change.
pub fn map_hotspots_to_responses(
    hotspots: &[Hotspot],
    git_meta: &HashMap<String, (String, String)>,
) -> Vec<HotspotResponse> {
    hotspots
        .iter()
        .enumerate()
        .map(|(idx, h)| {
            let path_str = h.path.to_string_lossy().to_string();
            let (last_touched_at, contributor) = match lookup_git_meta(git_meta, &path_str) {
                Some((ts, author)) => (Some(ts.clone()), Some(author.clone())),
                None => (None, None),
            };
            let change_count = (h.frequency.max(1.0)).round() as u32;
            HotspotResponse {
                id: path_str.clone(),
                file_path: path_str,
                risk_level: risk_level_for_hotspot(h.display_score, h.complexity),
                risk_score: h.display_score,
                last_touched_at,
                contributor,
                change_count,
                rank: idx + 1,
                display_score: h.display_score,
                score: h.score,
                complexity: h.complexity,
                frequency: h.frequency,
                centrality: h.centrality,
            }
        })
        .collect()
}

/// `GET /api/verify/health` — overall verification health derived from the
/// latest `verification_runs` row.
///
/// Status mapping (documented for the reviewer):
/// - No runs recorded → `DEGRADED` with `message = "No verification runs
///   recorded"` and `lastRunAt = null`. This is NOT an error (200, not 404)
///   so the dashboard can render its empty state.
/// - Latest run `overall_pass = false` → `FAILING`.
/// - Latest run `overall_pass = true` but older than 7 days → `DEGRADED`
///   with `message = "Last verification run is stale (older than 7 days)"`.
///   (A stale failing run stays `FAILING` — failure takes precedence over
///   staleness.)
/// - Otherwise → `HEALTHY`. A passing, fresh run whose commands are all
///   `git --version` stays `HEALTHY` and sets `message` to the cheap-command
///   sentence. Any other fresh pass omits `message`.
#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VerificationHealthResponse {
    pub status: String,
    // NOTE: `last_run_at` is intentionally NOT `skip_serializing_if`-gated —
    // the frontend contract is `lastRunAt: string | null`, so the field MUST
    // be present in the JSON as `null` when there are no verification runs
    // (the dashboard empty state), not omitted.
    pub last_run_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub struct VerifyHistoryQuery {
    pub(crate) days: Option<u64>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VerificationTrendPoint {
    pub date: String,
    pub passed: u64,
    pub failed: u64,
}

/// `GET /api/verify/steps` — per-step aggregates across all history.
///
/// Returns a bare JSON array of `{ id, name, lastRunAt, averageDurationMs,
/// passRatePercent, recentFailures }` sorted ascending by step command.
///
/// `id` is the step's stable identifier (its `command` — the verify plan step
/// `src/verify/plan/mod.rs::VerificationStep` has no separate id field, and
/// `verification_results` only stores `command`). `name` is the friendly
/// label: the step's `description` from the most recent `verification_runs.
/// plan_json` that contains a step with that command, falling back to
/// `command` when no plan_json is available, fails to parse, or has no
/// matching step. `plan_json` is a serialized `VerificationPlan` (see
/// `verify::engine::persist_verify_report`); parse errors on any single row
/// are skipped so one malformed run cannot fail the whole endpoint.
///
/// `recentFailures` counts failures within the last 10 verification runs
/// (by `verification_runs.id DESC`). Flagged as an assumption.
#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VerificationStepResponse {
    pub id: String,
    pub name: String,
    pub last_run_at: String,
    pub average_duration_ms: f64,
    pub pass_rate_percent: f64,
    pub recent_failures: u64,
}

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub struct HotspotTrendQuery {
    pub(crate) days: Option<u64>,
    pub(crate) limit: Option<usize>,
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub struct HotspotTrendResponse {
    pub labels: Vec<String>,
    pub series: Vec<HotspotTrendSeries>,
    pub truncated: bool,
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub struct HotspotTrendSeries {
    pub path: String,
    pub scores: Vec<f32>,
}

#[derive(Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub struct SecurityBoundariesResponse {
    pub meta: serde_json::Value,
    pub boundaries: serde_json::Value,
}

/// Smallest `days` value `GET /api/trends` uses; smaller requests are clamped up to it.
pub(crate) const TRENDS_DAYS_MIN: u64 = 1;
/// Largest `days` value `GET /api/trends` uses; larger requests are clamped down to it.
pub(crate) const TRENDS_DAYS_MAX: u64 = 365;
/// `days` used by `GET /api/trends` when the query omits it.
pub(crate) const TRENDS_DAYS_DEFAULT: u64 = 90;

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub struct TrendsQuery {
    /// Number of days of history, 1 to 365 (default 90); values outside the range are clamped, not rejected.
    #[cfg_attr(
        any(test, feature = "openapi", feature = "web"),
        param(minimum = 1, maximum = 365)
    )]
    #[cfg_attr(
        any(test, feature = "openapi", feature = "web"),
        schema(minimum = 1, maximum = 365)
    )]
    pub(crate) days: Option<u64>,
}

#[derive(Debug, Serialize, Clone)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrendPointDto {
    pub(crate) date: String,
    pub(crate) score: f64,
    pub(crate) changes: i64,
    pub(crate) high_risk_count: i64,
}

#[derive(Debug, Serialize, Clone)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrendsResponse {
    pub(crate) data: Vec<TrendPointDto>,
    /// Newest stored day when `data` is empty and `project_trend_days` has a
    /// day outside the requested window. Omitted when the table is empty or
    /// `data` is non-empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_day: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[cfg_attr(
    any(test, feature = "openapi", feature = "web"),
    derive(IntoParams, ToSchema)
)]
pub struct KnowledgeGraphQuery {
    pub(crate) limit: Option<usize>,
    pub(crate) focus: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub struct KnowledgeGraphResponse {
    pub nodes: Vec<KgNode>,
    pub edges: Vec<KgEdge>,
    pub truncated: bool,
    /// Set when the stored graph must be refreshed; names the command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub struct KgNode {
    pub id: String,
    pub label: String,
    pub category: String,
    pub risk_score: f64,
    pub file_path: String,
    pub complexity: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
pub struct KgEdge {
    pub source: String,
    pub target: String,
    pub relation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance_id: Option<String>,
}

/// `GET /api/compliance/summary` — aggregate cryptographic validity and audit
/// completion rates over the ledger, plus the recent hotspot delta.
///
/// Response (camelCase):
/// - `totalSigned`: count of ledger entries with BOTH `signature` and
///   `public_key` present (i.e. signed rows, regardless of whether the
///   signature currently verifies).
/// - `validityPercent`: `valid_count / total_entries * 100.0` rounded to 2dp,
///   where `valid_count` is the number of entries whose signature verifies
///   against the stored public key (or, for unsigned rows when
///   `intent.require_signing` is false, the row is NOT counted as valid —
///   only cryptographically VALID rows contribute). `0.0` when there are no
///   entries.
/// - `lastAuditAt`: the most recent `committed_at` among entries classified
///   VALID (the last verifiably-signed event). `null` when there are no
///   VALID entries / no entries. This field is intentionally NOT
///   `skip_serializing_if`-gated — the frontend contract is
///   `lastAuditAt: string | null`, so it MUST serialize as `null` in the
///   empty state (matches E1's `lastRunAt` contract).
/// - `hotspotDeltaPercent`: see `fetch_hotspot_delta_percent`.
///
/// No-DB path (ledger.db absent): returns
/// `{ totalSigned: 0, validityPercent: 0.0, lastAuditAt: null,
/// hotspotDeltaPercent: 0.0 }` with HTTP 200 — the dashboard empty state,
/// NOT an error.
#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComplianceSummaryResponse {
    pub total_signed: u64,
    pub validity_percent: f64,
    // NOTE: intentionally NOT `skip_serializing_if`-gated — the frontend
    // contract is `lastAuditAt: string | null`, so the field MUST be present
    // as `null` in the empty state, not omitted.
    pub last_audit_at: Option<String>,
    pub hotspot_delta_percent: f64,
}

/// `GET /api/compliance/signatures` — per-entry signature status for the
/// recent ledger.
///
/// Returns a bare JSON array of `{ txId, entity, summary, committedAt,
/// status, category, signerFingerprint, signerKnown }` (camelCase) sorted by
/// `committed_at` DESC, bounded to the most recent
/// `COMPLIANCE_SIGNATURES_LIMIT` (100) entries.
///
/// `status` is the string `VALID` | `INVALID` | `SKIPPED`:
/// - `(Some(sig), Some(pub))` → `verify_signature(...)` → `VALID` if true,
///   else `INVALID`.
/// - otherwise (no signature) → `INVALID` when `intent.require_signing` is
///   true (the CLI labels this `UNSIGNED`; the dashboard status set is
///   `{VALID,INVALID,SKIPPED}` per the E2 spec, so `UNSIGNED` maps to
///   `INVALID`), else `SKIPPED`.
///
/// `category` is the `Category` enum's `Display` form (e.g. `"FEATURE"`).
///
/// No-DB path → empty array `[]` (200, not an error).
#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "openapi", feature = "web"), derive(ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComplianceSignatureEntry {
    pub tx_id: String,
    pub entity: String,
    pub summary: String,
    pub committed_at: String,
    pub status: String,
    pub category: String,
    /// The first 16 hex characters of the entry's stored public key, as the CLI
    /// prints it. `null` when the entry has no key, or when the stored value is
    /// not a 64-character hex key.
    pub signer_fingerprint: Option<String>,
    /// Whether that key is in `intent.trusted_public_keys`. It does not say
    /// that the signature is valid: see `status`. `null` when the entry has no
    /// key or the configuration cannot be read, `false` for a stored value that
    /// is not a key.
    pub signer_known: Option<bool>,
}

#[cfg(test)]
mod hotspot_dto_tests {
    use super::*;
    use crate::impact::packet::Hotspot;
    use camino::Utf8PathBuf;
    use std::path::PathBuf;

    fn make_hotspot(path: &str, score: f32, display_score: f32, frequency: f64) -> Hotspot {
        Hotspot {
            path: PathBuf::from(path),
            score,
            display_score,
            complexity: 10,
            frequency,
            centrality: None,
        }
    }

    #[test]
    fn risk_level_critical_at_threshold_4() {
        assert_eq!(risk_level_from_display_score(4.0), "CRITICAL");
    }

    #[test]
    fn risk_level_high_just_below_critical() {
        assert_eq!(risk_level_from_display_score(3.99), "HIGH");
    }

    #[test]
    fn risk_level_high_at_threshold_3() {
        assert_eq!(risk_level_from_display_score(3.0), "HIGH");
    }

    #[test]
    fn risk_level_medium_at_threshold_2() {
        assert_eq!(risk_level_from_display_score(2.0), "MEDIUM");
    }

    #[test]
    fn risk_level_low_just_below_medium() {
        assert_eq!(risk_level_from_display_score(1.99), "LOW");
    }

    #[test]
    fn risk_level_low_at_zero() {
        assert_eq!(risk_level_from_display_score(0.0), "LOW");
    }

    #[test]
    fn hotspot_level_is_limited_by_complexity() {
        let cases = [
            (5.0, 0, "MEDIUM"),
            (5.0, 9, "MEDIUM"),
            (5.0, 10, "HIGH"),
            (5.0, 19, "HIGH"),
            (5.0, 20, "CRITICAL"),
            (3.5, 9, "MEDIUM"),
            (3.5, 10, "HIGH"),
            (1.0, 9, "LOW"),
        ];
        for (score, complexity, expected) in cases {
            assert_eq!(
                risk_level_for_hotspot(score, complexity),
                expected,
                "score={score} complexity={complexity}"
            );
        }
        // The mapper passes the complexity on (`make_hotspot` sets 10).
        let responses =
            map_hotspots_to_responses(&[make_hotspot("src/a.rs", 0.9, 4.5, 5.0)], &HashMap::new());
        assert_eq!(responses[0].risk_level, "HIGH");
    }

    #[test]
    fn change_count_floors_at_1() {
        let hotspots = vec![make_hotspot("src/main.rs", 0.5, 3.0, 0.4)];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(responses[0].change_count, 1);
    }

    #[test]
    fn change_count_rounds_frequency() {
        let hotspots = vec![make_hotspot("src/main.rs", 0.5, 3.0, 2.6)];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(responses[0].change_count, 3);
    }

    #[test]
    fn rank_is_1_based() {
        let hotspots = vec![
            make_hotspot("src/a.rs", 0.9, 4.5, 5.0),
            make_hotspot("src/b.rs", 0.7, 3.5, 3.0),
            make_hotspot("src/c.rs", 0.5, 2.5, 1.0),
        ];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(responses[0].rank, 1);
        assert_eq!(responses[1].rank, 2);
        assert_eq!(responses[2].rank, 3);
    }

    #[test]
    fn git_meta_null_for_unknown_file() {
        let hotspots = vec![make_hotspot("src/unknown.rs", 0.5, 3.0, 1.0)];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert!(responses[0].last_touched_at.is_none());
        assert!(responses[0].contributor.is_none());
    }

    #[test]
    fn git_meta_populated_for_known_file() {
        let hotspots = vec![make_hotspot("src/main.rs", 0.5, 3.0, 1.0)];
        let mut git_meta = HashMap::new();
        git_meta.insert(
            "src/main.rs".to_string(),
            ("2024-06-01T12:00:00+00:00".to_string(), "Alice".to_string()),
        );
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(
            responses[0].last_touched_at.as_deref(),
            Some("2024-06-01T12:00:00+00:00")
        );
        assert_eq!(responses[0].contributor.as_deref(), Some("Alice"));
    }

    #[test]
    fn git_meta_lookup_normalizes_backslashes() {
        let hotspots = vec![make_hotspot("src\\main.rs", 0.5, 3.0, 1.0)];
        let mut git_meta = HashMap::new();
        git_meta.insert(
            "src/main.rs".to_string(),
            ("2024-06-01T12:00:00+00:00".to_string(), "Bob".to_string()),
        );
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(responses[0].contributor.as_deref(), Some("Bob"));
    }

    #[test]
    fn backward_compat_fields_preserved() {
        let hotspots = vec![make_hotspot("src/main.rs", 0.42, 3.5, 7.5)];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        let r = &responses[0];
        assert!((r.display_score - 3.5).abs() < 1e-6);
        assert!((r.score - 0.42).abs() < 1e-6);
        assert_eq!(r.complexity, 10);
        assert!((r.frequency - 7.5).abs() < 1e-6);
        assert!(r.centrality.is_none());
    }

    #[test]
    fn id_equals_file_path() {
        let hotspots = vec![make_hotspot("src/main.rs", 0.5, 3.0, 1.0)];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(responses[0].id, "src/main.rs");
        assert_eq!(responses[0].file_path, "src/main.rs");
    }

    #[test]
    fn risk_score_equals_display_score() {
        let hotspots = vec![make_hotspot("src/main.rs", 0.5, 3.72, 1.0)];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert!((responses[0].risk_score - 3.72).abs() < 1e-6);
    }

    #[test]
    fn empty_hotspots_produces_empty_response() {
        let hotspots: Vec<Hotspot> = Vec::new();
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert!(responses.is_empty());
    }

    #[test]
    fn centrality_copied_when_present() {
        let mut h = make_hotspot("src/main.rs", 0.5, 3.0, 1.0);
        h.centrality = Some(42);
        let hotspots = vec![h];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(responses[0].centrality, Some(42));
    }

    #[test]
    fn utf8_path_preserved() {
        let hotspots = vec![make_hotspot("src/h\u{e9}llo.rs", 0.5, 3.0, 1.0)];
        let git_meta = HashMap::new();
        let responses = map_hotspots_to_responses(&hotspots, &git_meta);
        assert_eq!(responses[0].file_path, "src/h\u{e9}llo.rs");
    }

    // Suppress unused import warning - Utf8PathBuf is used in production code
    // outside tests but we import it here for completeness.
    #[test]
    fn _utf8_path_buf_import_marker() {
        let _ = Utf8PathBuf::from("marker");
    }

    #[test]
    fn kg_node_serializes_file_path_and_complexity() {
        let node = KgNode {
            id: "urn:ledgerful:file:src/main.rs".to_string(),
            label: "src/main.rs".to_string(),
            category: "file".to_string(),
            risk_score: 3.5,
            file_path: "src/main.rs".to_string(),
            complexity: 7,
            metadata: None,
        };
        let json = serde_json::to_value(node).unwrap();
        assert_eq!(json["file_path"].as_str(), Some("src/main.rs"));
        assert_eq!(json["complexity"].as_i64(), Some(7));
    }

    #[test]
    fn ledger_entry_response_omits_reason_kind_on_body() {
        let mut entry = crate::ledger::types::LedgerEntry {
            id: 1,
            tx_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string(),
            category: crate::ledger::types::Category::Bugfix,
            entry_type: crate::ledger::types::EntryType::Implementation,
            entity: "e".to_string(),
            entity_normalized: "e".to_string(),
            change_type: crate::ledger::types::ChangeType::Modify,
            summary: "s".to_string(),
            reason: "Store a substantive why.".to_string(),
            is_breaking: false,
            committed_at: "2026-09-12T00:00:00Z".to_string(),
            verification_status: None,
            verification_basis: None,
            outcome_notes: None,
            origin: "LOCAL".to_string(),
            trace_id: None,
            signature: None,
            public_key: None,
            risk: Some("HIGH".to_string()),
            related_tickets: None,
            author: "t".to_string(),
            observed: None,
            prev_hash: None,
            sig_version: 2,
        };
        let body = serde_json::to_value(LedgerEntryResponse::from(entry.clone())).unwrap();
        assert!(body.get("reason_kind").is_none(), "{body}");
        assert_eq!(body["risk_source"], "category");
        entry.reason = "Co-authored-by: Cursor <cursoragent@cursor.com>".to_string();
        let trailer = serde_json::to_value(LedgerEntryResponse::from(entry)).unwrap();
        assert_eq!(trailer["reason_kind"], "trailer");
    }
}
