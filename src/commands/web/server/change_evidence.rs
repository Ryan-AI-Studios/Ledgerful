//! Outer response and tracing policy for the protected change evidence route.

use crate::change_evidence::{
    buffer::MemoryBudget,
    http_query::{ChangeEvidenceQuery, parse_change_evidence_query},
    http_verification::VerificationSection,
    http_worker::{DetachedResponse, WorkerContext, WorkerError},
    opaque::AttestationEvidence,
    pack_store::{
        Observation, is_evidence_budget_failure,
        passive_db::{
            PassiveReadError, PassiveRequest, PassiveSelection, ScopeCause, ScopedExactPair,
            prove_live_checkout,
        },
    },
};
use crate::commands::web::{error::WebError, state::AppState};
use crate::state::layout::{Layout, StateDirOrigin};
use crate::state::storage::change_evidence::{
    http::{BaselineCandidate, BaselineVerdict, SelectionMetadata},
    writes::prepared::{
        ComparableComparison, GitPartialReason, IncomparableComparison, PreparationRefusal,
        PreparedComparison, PreparedFile, PreparedGit, PreparedIndexMarker, PreparedRecheck,
        PreparedRecord,
    },
};
use axum::extract::{Extension, OriginalUri, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::time::Instant;

const PATH: &str = "/api/change-evidence";
const REQUEST_BUDGET: Duration = Duration::from_millis(3500);
// One retained scope observation brackets both SQL snapshots. Budget the
// native anchor reacquisitions and both discovery passes on that same meter.
const RETAINED_PROOF_WORK_UNITS: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(super) struct EvidenceDeadline(pub(super) Instant);

pub(super) fn is_evidence_request(request: &Request) -> bool {
    request
        .extensions()
        .get::<OriginalUri>()
        .map_or_else(|| request.uri(), |uri| &uri.0)
        .path()
        == PATH
}

/// Run outside Host, peer, CORS, rate, and token policy so denial responses
/// receive the same cache directive. Those policies keep their existing order.
pub(super) async fn response_boundary(mut request: Request, next: Next) -> Response {
    let evidence = is_evidence_request(&request);
    if evidence {
        request
            .extensions_mut()
            .insert(EvidenceDeadline(Instant::now() + REQUEST_BUDGET));
    }

    let mut response = next.run(request).await;
    if evidence {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

#[derive(Clone, Copy)]
enum Problem {
    InvalidQuery,
    PairNotFound,
    Disabled,
    Uninitialized,
    SchemaIncompatible,
    ScopeUnavailable(ScopeCause),
    StorageBusy,
    WorkerSaturated,
    RequestBudget,
    Internal,
}

impl Problem {
    fn response(self) -> Response {
        let (status, body): (StatusCode, Cow<'static, str>) = match self {
            Self::InvalidQuery => (
                StatusCode::BAD_REQUEST,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Bad Request","status":400,"reasonCode":"invalid-query"}"#,
                ),
            ),
            Self::PairNotFound => (
                StatusCode::NOT_FOUND,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Not Found","status":404,"reasonCode":"pair-not-found"}"#,
                ),
            ),
            Self::Disabled => (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"disabled"}"#,
                ),
            ),
            Self::Uninitialized => (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"uninitialized"}"#,
                ),
            ),
            Self::SchemaIncompatible => (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"schema-incompatible"}"#,
                ),
            ),
            Self::ScopeUnavailable(cause) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Owned(format!(
                    r#"{{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"scope-unavailable","causeCode":"{}"}}"#,
                    cause.code()
                )),
            ),
            Self::StorageBusy => (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"storage-busy"}"#,
                ),
            ),
            Self::WorkerSaturated => (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"worker-saturated"}"#,
                ),
            ),
            Self::RequestBudget => (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"request-budget"}"#,
                ),
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Internal Server Error","status":500,"reasonCode":"evidence-internal"}"#,
                ),
            ),
        };
        (
            status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            body,
        )
            .into_response()
    }
}

impl From<WorkerError> for Problem {
    fn from(error: WorkerError) -> Self {
        match error {
            WorkerError::Saturated => Self::WorkerSaturated,
            WorkerError::Deadline | WorkerError::Cancelled | WorkerError::TooLarge => {
                Self::RequestBudget
            }
            WorkerError::Join | WorkerError::Registration | WorkerError::Storage => Self::Internal,
            WorkerError::PassiveRead(error) => match error {
                PassiveReadError::PairNotFound => Self::PairNotFound,
                PassiveReadError::Uninitialized => Self::Uninitialized,
                PassiveReadError::SchemaIncompatible => Self::SchemaIncompatible,
                PassiveReadError::ScopeUnavailable(cause) => Self::ScopeUnavailable(cause),
                PassiveReadError::StorageBusy => Self::StorageBusy,
                PassiveReadError::RequestBudget => Self::RequestBudget,
                PassiveReadError::Internal => Self::Internal,
            },
        }
    }
}

fn scope_error(cause: ScopeCause) -> WorkerError {
    WorkerError::PassiveRead(PassiveReadError::ScopeUnavailable(cause))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DerivationFailure {
    RequestBudget,
    HistoryOnly,
}

/// Classify an underivable parent-tree attestation context before any passive
/// snapshot. Exhausted request budgets abort before the snapshot; missing,
/// invalid, aliased, unsafe or over-limit trees read scoped attempt history only.
fn attestation_derivation_failure(reason: &'static str) -> DerivationFailure {
    if is_evidence_budget_failure(reason) {
        DerivationFailure::RequestBudget
    } else {
        DerivationFailure::HistoryOnly
    }
}

/// The cause of a failed pack-inventory confirmation: the one reason that names a changed
/// inventory, otherwise the confirmation step itself. The pack store's reason is not forwarded.
fn inventory_scope_cause(reason: &'static str) -> ScopeCause {
    match reason {
        "inventory-changed" => ScopeCause::InventoryChanged,
        _ => ScopeCause::InventoryConfirm,
    }
}

/// The cause of a failed local Git configuration confirmation, as for the inventory.
fn git_config_scope_cause(reason: &'static str) -> ScopeCause {
    match reason {
        "git-config-changed" => ScopeCause::GitConfigChanged,
        _ => ScopeCause::GitConfigConfirm,
    }
}

#[derive(utoipa::ToSchema)]
#[allow(dead_code, reason = "Schema of the fixed problem responses")]
#[serde(rename_all = "camelCase")]
struct EvidenceProblemSchema {
    #[serde(rename = "type")]
    kind: String,
    title: String,
    status: u16,
    reason_code: String,
    /// Diagnostic present only when reasonCode is scope-unavailable; an open-ended label that
    /// must not be branched on.
    cause_code: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
struct EvidenceResponse {
    schema_version: u8,
    repo_scope: String,
    display_name: String,
    head: String,
    base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline_digest: Option<String>,
    git: GitSection,
    baseline_candidates: BaselineCandidates,
    comparison: Comparison,
    verification: VerificationSection,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(
    tag = "status",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum GitSection {
    Ready {
        files: Vec<PreparedFile>,
        total: usize,
        omitted: usize,
    },
    Partial {
        files: Vec<PreparedFile>,
        #[serde(skip_serializing_if = "Option::is_none")]
        total: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        omitted: Option<usize>,
        #[serde(rename = "reasonCode", skip_serializing_if = "Option::is_none")]
        reason_code: Option<GitPartialReason>,
    },
    Unavailable {
        #[serde(rename = "reasonCode")]
        reason_code: GitReason,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "kebab-case")]
enum GitReason {
    NotPrepared,
    GitFilesUnavailable,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(
    tag = "status",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum BaselineCandidates {
    Ready {
        items: Vec<BaselineCandidate>,
        complete: bool,
    },
    Unavailable {
        #[serde(rename = "reasonCode")]
        reason_code: CandidateReason,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "kebab-case")]
enum CandidateReason {
    CandidatesUnavailable,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(
    tag = "status",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum Comparison {
    SelectionRequired,
    Comparable {
        #[schema(value_type = String, format = DateTime)]
        #[serde(rename = "capturedAt")]
        captured_at: DateTime<Utc>,
        #[schema(value_type = String, format = DateTime)]
        #[serde(rename = "liveCheckedAt")]
        live_checked_at: DateTime<Utc>,
        #[serde(flatten)]
        evidence: Box<ComparableComparison>,
    },
    Incomparable {
        #[serde(flatten)]
        evidence: Box<IncomparableComparison>,
    },
    Unavailable {
        #[serde(rename = "reasonCode")]
        reason_code: ComparisonReason,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum ComparisonReason {
    Baseline(BaselineVerdict),
    Preparation(PreparationRefusal),
}

impl Comparison {
    fn unavailable(reason: BaselineVerdict) -> Self {
        Self::Unavailable {
            reason_code: ComparisonReason::Baseline(reason),
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/change-evidence",
    operation_id = "getChangeEvidence",
    tag = "changes",
    security(("changeEvidenceBearer" = [])),
    params(
        ("repoScope" = String, Query, description = "Opaque serving repository scope UUID"),
        ("head" = String, Query, description = "Full lowercase SHA-1 commit ID"),
        ("base" = String, Query, description = "Full lowercase SHA-1 only-parent commit ID"),
        ("baselineName" = Option<String>, Query, description = "Exact attested baseline name; requires baselineDigest"),
        ("baselineDigest" = Option<String>, Query, description = "Exact blake3 payload digest; requires baselineName"),
    ),
    responses(
        (status = 200, description = "Validated exact-pair evidence", body = EvidenceResponse),
        (status = 400, description = "Invalid evidence query", content_type = "application/problem+json", body = EvidenceProblemSchema),
        (status = 403, description = "Authorization or policy denied", content_type = "application/problem+json", body = crate::commands::web::error::ProblemDetail),
        (status = 404, description = "Exact pair unavailable", content_type = "application/problem+json", body = EvidenceProblemSchema),
        (status = 429, description = "Rate limited", content_type = "application/problem+json", body = crate::commands::web::error::ProblemDetail),
        (status = 500, description = "Inconsistent evidence infrastructure", content_type = "application/problem+json", body = EvidenceProblemSchema),
        (status = 503, description = "Evidence serving unavailable or request budget exhausted", content_type = "application/problem+json", body = EvidenceProblemSchema),
    )
)]
pub(crate) async fn get_change_evidence(
    State(state): State<Arc<AppState>>,
    Extension(EvidenceDeadline(deadline)): Extension<EvidenceDeadline>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if headers
        .get_all(header::ORIGIN)
        .iter()
        .any(|origin| !super::middleware::origin_is_loopback(origin))
    {
        return WebError::Forbidden.into_response();
    }
    let Ok(query) = parse_change_evidence_query(uri.query().unwrap_or_default().as_bytes()) else {
        return Problem::InvalidQuery.response();
    };
    if state.change_evidence_disabled {
        return Problem::Disabled.response();
    }
    let Some(origin) = state.change_evidence_origin else {
        return Problem::ScopeUnavailable(ScopeCause::OriginUnset).response();
    };
    let layout = state.layout.clone();
    let worker = match state
        .change_evidence_workers
        .try_start(deadline, move |worker| {
            read_response(query, &layout, origin, &worker)
        }) {
        Ok(worker) => worker,
        Err(error) => return Problem::from(error).response(),
    };
    match worker.wait().await {
        Ok(body) => (
            [(header::CONTENT_TYPE, "application/json")],
            body.into_bytes().into_vec(),
        )
            .into_response(),
        Err(error) => Problem::from(error).response(),
    }
}

fn read_response(
    query: ChangeEvidenceQuery,
    layout: &Layout,
    origin: StateDirOrigin,
    worker: &WorkerContext,
) -> Result<DetachedResponse, WorkerError> {
    let check = || {
        if worker.interrupted().load(Ordering::Acquire)
            || std::time::Instant::now() >= worker.deadline()
        {
            return Err(WorkerError::Deadline);
        }
        Ok(())
    };
    let memory = MemoryBudget::new(32 * 1024 * 1024);
    let read_bytes = std::sync::atomic::AtomicUsize::new(64 * 1024 * 1024);
    let mut observation = Observation::open_scoped_passive(
        layout,
        origin,
        worker.deadline(),
        worker.interrupted(),
        &read_bytes,
        RETAINED_PROOF_WORK_UNITS,
        &memory,
    )
    .map_err(|_| scope_error(ScopeCause::OpenScope))?;
    observation
        .observe_local_git_config()
        .map_err(|_| scope_error(ScopeCause::GitConfigObserve))?;
    let pair = match observation.observe_scoped_commit_pair(layout, origin, query.head, query.base)
    {
        Ok(pair) => pair,
        Err(PassiveReadError::PairNotFound) => {
            // Preserve store-unavailable precedence for an invalid pair. A valid
            // pair takes its initial scope and evidence from one read snapshot.
            observation
                .read_passive_evidence(layout, origin, worker, PassiveRequest::Scope)
                .map_err(WorkerError::PassiveRead)?;
            return Err(WorkerError::PassiveRead(PassiveReadError::PairNotFound));
        }
        Err(error) => return Err(WorkerError::PassiveRead(error)),
    };
    let parent_attestation = match observation
        .attestation_evidence_for_tree(pair.commits().parent, pair.commits().parent_tree)
    {
        Ok(evidence) => evidence,
        Err(reason) => match attestation_derivation_failure(reason) {
            DerivationFailure::RequestBudget => {
                return Err(WorkerError::PassiveRead(PassiveReadError::RequestBudget));
            }
            DerivationFailure::HistoryOnly => {
                let read = observation
                    .read_passive_evidence(
                        layout,
                        origin,
                        worker,
                        PassiveRequest::History {
                            scope: query.repo_scope,
                            proof: &pair,
                        },
                    )
                    .map_err(WorkerError::PassiveRead)?;
                observation
                    .confirm_pack_inventory()
                    .map_err(|reason| scope_error(inventory_scope_cause(reason)))?;
                observation
                    .confirm_local_git_config()
                    .map_err(|reason| scope_error(git_config_scope_cause(reason)))?;
                check()?;
                let history = match read.history {
                    Some(Ok(history)) => Some(history),
                    Some(Err(PassiveReadError::RequestBudget)) => {
                        return Err(WorkerError::Deadline);
                    }
                    Some(Err(_)) | None => None,
                };
                let display_name = super::handlers::safe_discovery_label(Some(
                    layout.root.file_name().unwrap_or_default(),
                ));
                let mut response = EvidenceResponse {
                    schema_version: 1,
                    repo_scope: read.scope.to_string(),
                    display_name,
                    head: pair.commits().head.to_string(),
                    base: pair.commits().parent.to_string(),
                    baseline_name: query.baseline_name,
                    baseline_digest: query.baseline_digest,
                    git: GitSection::Unavailable {
                        reason_code: GitReason::GitFilesUnavailable,
                    },
                    baseline_candidates: BaselineCandidates::Unavailable {
                        reason_code: CandidateReason::CandidatesUnavailable,
                    },
                    comparison: Comparison::unavailable(BaselineVerdict::LiveProofUnavailable),
                    verification: VerificationSection::from_history(
                        history,
                        Utc::now(),
                        TimeDelta::days(7),
                    ),
                };
                loop {
                    match DetachedResponse::serialize(&response) {
                        Err(WorkerError::TooLarge) if response.trim_sample() => check()?,
                        result => return result,
                    }
                }
            }
        },
    };
    let read = observation
        .read_passive_evidence(
            layout,
            origin,
            worker,
            PassiveRequest::Full(PassiveSelection {
                scope: query.repo_scope,
                proof: &pair,
                baseline: query
                    .baseline_name
                    .as_deref()
                    .zip(query.baseline_digest.as_deref()),
                earlier: None,
                attestation: &parent_attestation,
            }),
        )
        .map_err(WorkerError::PassiveRead)?;
    observation
        .confirm_pack_inventory()
        .map_err(|reason| scope_error(inventory_scope_cause(reason)))?;
    observation
        .confirm_local_git_config()
        .map_err(|reason| scope_error(git_config_scope_cause(reason)))?;
    check()?;
    let history = match read.history {
        Some(Ok(history)) => Some(history),
        Some(Err(PassiveReadError::RequestBudget)) => return Err(WorkerError::Deadline),
        Some(Err(_)) | None => None,
    };
    let candidates = read.candidates.and_then(Result::ok);
    let eligible = candidates
        .as_ref()
        .is_some_and(|page| !page.items.is_empty());
    let complete_empty = candidates
        .as_ref()
        .is_some_and(|page| page.complete && page.items.is_empty());
    let baseline_candidates = match candidates {
        Some(page) => BaselineCandidates::Ready {
            items: page.items,
            complete: page.complete,
        },
        None => BaselineCandidates::Unavailable {
            reason_code: CandidateReason::CandidatesUnavailable,
        },
    };
    let now = Utc::now();
    let mut git = read.pair_git;
    let comparison = match (read.selection, read.prepared) {
        (Some(Ok(SelectionMetadata::Eligible)), Ok(Some(record))) => {
            let proof = ProofRequest {
                query: &query,
                pair: &pair,
                layout,
                origin,
                worker,
                memory: &memory,
                read_bytes: &read_bytes,
                attestation: &parent_attestation,
            }
            .prove(&mut observation, &record, read.prepared_recheck, now);
            git = Ok(Some(record.evidence.git));
            match (proof, record.evidence.comparison) {
                (Err(reason), _) => Comparison::unavailable(reason),
                (Ok(()), PreparedComparison::Comparable(evidence)) => {
                    let captured_at = record.captured_at.ok_or(WorkerError::Storage)?;
                    Comparison::Comparable {
                        captured_at,
                        live_checked_at: Utc::now(),
                        evidence,
                    }
                }
                (Ok(()), PreparedComparison::Incomparable(evidence)) => {
                    Comparison::Incomparable { evidence }
                }
                (Ok(()), PreparedComparison::Unavailable { reason_code }) => {
                    Comparison::Unavailable {
                        reason_code: ComparisonReason::Preparation(reason_code),
                    }
                }
            }
        }
        (selection, stored) => {
            let prepared_readable = stored.is_ok();
            if let Ok(Some(record)) = stored {
                git = Ok(Some(record.evidence.git));
            }
            match selection {
                Some(Ok(SelectionMetadata::Unavailable(reason))) => Comparison::unavailable(reason),
                Some(Ok(SelectionMetadata::Eligible)) if prepared_readable => {
                    Comparison::unavailable(BaselineVerdict::NotPrepared)
                }
                None if eligible => Comparison::SelectionRequired,
                None if complete_empty => Comparison::unavailable(BaselineVerdict::NotPrepared),
                _ => Comparison::unavailable(BaselineVerdict::LiveProofUnavailable),
            }
        }
    };
    check()?;
    let git = match git {
        Ok(Some(PreparedGit::Ready {
            files,
            total,
            omitted,
        })) => GitSection::Ready {
            files,
            total,
            omitted,
        },
        Ok(Some(PreparedGit::Partial {
            files,
            total,
            omitted,
            reason_code,
        })) => GitSection::Partial {
            files,
            total,
            omitted,
            reason_code,
        },
        Ok(None) => GitSection::Unavailable {
            reason_code: GitReason::NotPrepared,
        },
        _ => GitSection::Unavailable {
            reason_code: GitReason::GitFilesUnavailable,
        },
    };
    let display_name =
        super::handlers::safe_discovery_label(Some(layout.root.file_name().unwrap_or_default()));
    let mut response = EvidenceResponse {
        schema_version: 1,
        repo_scope: read.scope.to_string(),
        display_name,
        head: pair.commits().head.to_string(),
        base: pair.commits().parent.to_string(),
        baseline_name: query.baseline_name,
        baseline_digest: query.baseline_digest,
        git,
        baseline_candidates,
        comparison,
        verification: VerificationSection::from_history(history, now, TimeDelta::days(7)),
    };
    loop {
        match DetachedResponse::serialize(&response) {
            Err(WorkerError::TooLarge) if response.trim_sample() => check()?,
            result => return result,
        }
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn read_response_for_test(
    query: ChangeEvidenceQuery,
    layout: &Layout,
    origin: StateDirOrigin,
    worker: &WorkerContext,
) -> Result<DetachedResponse, WorkerError> {
    read_response(query, layout, origin, worker)
}

fn current_guard(
    observation: &mut Observation<'_>,
    pair: &ScopedExactPair,
    layout: &Layout,
    origin: StateDirOrigin,
    revision_changed: BaselineVerdict,
) -> Result<(), BaselineVerdict> {
    match observation.confirm_scoped_guard(layout, origin, pair.commits().head) {
        Ok(guard) if &guard == pair.guard() => Ok(()),
        Err("head-mismatch") => Err(revision_changed),
        Err("refs-changed") => Err(BaselineVerdict::HeadMoved),
        _ => Err(BaselineVerdict::LiveProofUnavailable),
    }
}

fn proof_clock(
    captured_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<(), BaselineVerdict> {
    let captured_at = captured_at.ok_or(BaselineVerdict::ProofTimeInvalid)?;
    let age = now - captured_at;
    if age < TimeDelta::zero() {
        Err(BaselineVerdict::ProofTimeFuture)
    } else if age > TimeDelta::days(7) {
        Err(BaselineVerdict::ProofStale)
    } else {
        Ok(())
    }
}

fn require_index_age(
    indexed_at: &str,
    threshold_days: u64,
    now: DateTime<Utc>,
) -> Result<(), BaselineVerdict> {
    use crate::index::staleness::{IndexFreshnessState, age_with_index_timestamp};
    let indexed_at = DateTime::parse_from_rfc3339(indexed_at)
        .map_err(|_| BaselineVerdict::IndexStale)?
        .with_timezone(&Utc);
    // Population does not change the landed age boundary. Comparable input
    // already carries independently validated coverage.
    match age_with_index_timestamp(true, indexed_at, now, threshold_days) {
        Some((IndexFreshnessState::FreshPopulated, _)) => Ok(()),
        _ => Err(BaselineVerdict::IndexStale),
    }
}

fn recheck_verdict(
    check: Option<Result<PreparedRecheck, PassiveReadError>>,
) -> Result<(), BaselineVerdict> {
    match check {
        Some(Ok(PreparedRecheck::Current)) => Ok(()),
        Some(Ok(PreparedRecheck::IndexChanged)) => Err(BaselineVerdict::IndexStale),
        _ => Err(BaselineVerdict::LiveProofUnavailable),
    }
}

struct ProofRequest<'a> {
    query: &'a ChangeEvidenceQuery,
    pair: &'a ScopedExactPair,
    layout: &'a Layout,
    origin: StateDirOrigin,
    worker: &'a WorkerContext,
    memory: &'a MemoryBudget,
    read_bytes: &'a std::sync::atomic::AtomicUsize,
    attestation: &'a AttestationEvidence,
}

impl ProofRequest<'_> {
    fn prove(
        &self,
        observation: &mut Observation<'_>,
        record: &PreparedRecord,
        first_recheck: Option<Result<PreparedRecheck, PassiveReadError>>,
        now: DateTime<Utc>,
    ) -> Result<(), BaselineVerdict> {
        current_guard(
            observation,
            self.pair,
            self.layout,
            self.origin,
            BaselineVerdict::HistoricalHead,
        )?;
        proof_clock(record.captured_at, now)?;
        recheck_verdict(first_recheck)?;
        let marker = record.evidence.index_marker.as_ref();
        let comparable = matches!(
            &record.evidence.comparison,
            PreparedComparison::Comparable(_)
        );
        prove_live_checkout(
            self.layout,
            self.origin,
            self.worker,
            self.memory,
            self.read_bytes,
            self.pair,
        )?;
        if let Some(marker) = marker {
            self.confirm_policy(observation, marker, comparable.then_some(now))?;
        }
        let repeat = observation
            .read_passive_evidence(
                self.layout,
                self.origin,
                self.worker,
                PassiveRequest::Full(PassiveSelection {
                    scope: self.query.repo_scope,
                    proof: self.pair,
                    baseline: self
                        .query
                        .baseline_name
                        .as_deref()
                        .zip(self.query.baseline_digest.as_deref()),
                    earlier: Some(record),
                    attestation: self.attestation,
                }),
            )
            .map_err(|_| BaselineVerdict::LiveProofUnavailable)?;
        recheck_verdict(repeat.prepared_recheck)?;
        current_guard(
            observation,
            self.pair,
            self.layout,
            self.origin,
            BaselineVerdict::HeadMoved,
        )?;
        if let Some(marker) = marker {
            self.confirm_policy(observation, marker, comparable.then(Utc::now))?;
        }
        Ok(())
    }

    fn confirm_policy(
        &self,
        observation: &mut Observation<'_>,
        marker: &PreparedIndexMarker,
        age_at: Option<DateTime<Utc>>,
    ) -> Result<(), BaselineVerdict> {
        let days = confirm_config(observation, &marker.config_fingerprint)?;
        if let Some(now) = age_at {
            let indexed_at = marker
                .last_indexed_at
                .as_deref()
                .ok_or(BaselineVerdict::IndexStale)?;
            require_index_age(indexed_at, days, now)?;
        }
        confirm_discovery(observation, self.layout, &marker.discovery_fingerprint)
    }
}

fn confirm_discovery(
    observation: &mut Observation<'_>,
    layout: &Layout,
    expected: &str,
) -> Result<(), BaselineVerdict> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        match observation.evidence_discovery_fingerprint(layout) {
            Ok(observed) if observed == expected => Ok(()),
            Ok(_) => Err(BaselineVerdict::ConfigChanged),
            Err(_) => Err(BaselineVerdict::LiveProofUnavailable),
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (observation, layout, expected);
        Err(BaselineVerdict::LiveProofUnavailable)
    }
}

fn confirm_config(
    observation: &mut Observation<'_>,
    expected: &str,
) -> Result<u64, BaselineVerdict> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        match observation.evidence_index_config() {
            Ok((observed, days)) if observed == expected => Ok(days),
            Ok(_) => Err(BaselineVerdict::ConfigChanged),
            Err(_) => Err(BaselineVerdict::LiveProofUnavailable),
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (observation, expected);
        Err(BaselineVerdict::LiveProofUnavailable)
    }
}

impl EvidenceResponse {
    /// Preserve exact counts and signal when an oversized combined packet
    /// needs shorter deterministic changed-file or changed-edge samples.
    fn trim_sample(&mut self) -> bool {
        if let Comparison::Comparable { evidence, .. } = &mut self.comparison {
            let len = evidence.items.len();
            if len > 0 {
                let kept = len / 2;
                evidence.items.truncate(kept);
                evidence.sample.complete = false;
                evidence.sample.omitted += len - kept;
                return true;
            }
        }
        match &mut self.git {
            GitSection::Ready { files, total, .. } if !files.is_empty() => {
                let mut files = std::mem::take(files);
                files.truncate(files.len() / 2);
                self.git = GitSection::Partial {
                    omitted: Some(*total - files.len()),
                    total: Some(*total),
                    files,
                    reason_code: None,
                };
                true
            }
            GitSection::Partial { files, omitted, .. } if !files.is_empty() => {
                let len = files.len();
                files.truncate(len / 2);
                if let Some(omitted) = omitted {
                    *omitted += len - files.len();
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::middleware;
    use axum::routing::get;
    use tower::ServiceExt;

    const QUERY: &str = "repoScope=4826be00-5419-4a5a-9b51-27c0383dad03&head=0123456789abcdef0123456789abcdef01234567&base=abcdef0123456789abcdef0123456789abcdef01";
    const TOKEN: &str = "evidence-router-test";

    #[test]
    fn attestation_derivation_failures_abort_on_budgets_and_read_history_for_tree_limits() {
        for code in [
            "deadline",
            "interrupted",
            "work-cap",
            "memory-cap",
            "read-budget",
            "aggregate-cap",
            "pack-read-cap",
            "allocation",
            "allocation-cap",
        ] {
            assert_eq!(
                attestation_derivation_failure(code),
                DerivationFailure::RequestBudget,
                "{code} must abort before the passive snapshot"
            );
        }
        for code in [
            "tree-path-cap",
            "tree-depth-cap",
            "tree-walk-entry-cap",
            "tree-path-alias",
            "unsupported-tree-path",
            "unsupported-tree-mode",
            "missing-object",
            "invalid-tree-entry",
        ] {
            assert_eq!(
                attestation_derivation_failure(code),
                DerivationFailure::HistoryOnly,
                "{code} must read scoped attempt history only"
            );
        }
    }

    fn app(disabled: bool, restricted: bool) -> Router {
        let mut state = AppState::new(
            Layout::new("."),
            TOKEN.to_owned(),
            None,
            restricted.then(std::collections::HashSet::new),
            None,
        );
        state.change_evidence_disabled = disabled;
        super::super::router::router(Arc::new(state))
    }

    fn request(query: &str, host: &str, auth: bool, origin: Option<&str>) -> Request {
        let mut request = Request::builder()
            .uri(format!("{PATH}?{query}"))
            .header(header::HOST, host);
        if auth {
            request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        }
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        request.body(Body::empty()).unwrap()
    }

    async fn problem(response: Response, status: StatusCode, reason: Option<&str>) {
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        assert!(response.headers().get(header::LOCATION).is_none());
        let bytes = axum::body::to_bytes(response.into_body(), 512)
            .await
            .unwrap();
        let message: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(message["status"], status.as_u16());
        if let Some(reason) = reason {
            assert_eq!(message["reasonCode"], reason);
        }
        let raw = std::str::from_utf8(&bytes).unwrap();
        assert_no_leak(raw);
    }

    /// The body never echoes the query, the scope or the verification section.
    fn assert_no_leak(raw: &str) {
        for fragment in [
            "4826be00",
            "0123456789abcdef",
            "private-query",
            "repoScope",
            "verification",
        ] {
            assert!(!raw.contains(fragment), "response echoed {fragment}");
        }
    }

    #[test]
    fn a_prepared_row_can_outlive_its_retained_index_age_threshold() {
        let indexed = "2026-11-21T10:00:00Z";
        let prepared = DateTime::parse_from_rfc3339("2026-11-22T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let boundary = prepared + TimeDelta::days(1);
        assert!(proof_clock(Some(prepared), boundary).is_ok());
        assert!(require_index_age(indexed, 1, boundary - TimeDelta::nanoseconds(1)).is_ok());
        assert!(matches!(
            require_index_age(indexed, 1, boundary),
            Err(BaselineVerdict::IndexStale)
        ));
        assert!(require_index_age(indexed, 2, boundary).is_ok());
    }

    #[test]
    fn proof_age_uses_a_strict_seven_day_cutoff() {
        let now = DateTime::parse_from_rfc3339("2026-11-23T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(proof_clock(Some(now - TimeDelta::days(7)), now).is_ok());
        assert!(matches!(
            proof_clock(
                Some(now - TimeDelta::days(7) - TimeDelta::nanoseconds(1)),
                now
            ),
            Err(BaselineVerdict::ProofStale)
        ));
        assert!(matches!(
            proof_clock(Some(now + TimeDelta::nanoseconds(1)), now),
            Err(BaselineVerdict::ProofTimeFuture)
        ));
        assert!(matches!(
            proof_clock(None, now),
            Err(BaselineVerdict::ProofTimeInvalid)
        ));
    }

    #[tokio::test]
    async fn real_router_keeps_evidence_behind_shared_policies() {
        let router = app(true, false);
        for denied in [
            request(QUERY, "localhost", false, None),
            request(QUERY, "foreign.invalid", true, None),
            request(QUERY, "localhost", true, Some("https://foreign.invalid")),
        ] {
            problem(
                router.clone().oneshot(denied).await.unwrap(),
                StatusCode::FORBIDDEN,
                None,
            )
            .await;
        }
        let peer = app(true, true)
            .oneshot(request(QUERY, "localhost", true, None))
            .await
            .unwrap();
        problem(peer, StatusCode::FORBIDDEN, None).await;
        let malformed = router
            .clone()
            .oneshot(request("private-query=hidden", "localhost", true, None))
            .await
            .unwrap();
        problem(malformed, StatusCode::BAD_REQUEST, Some("invalid-query")).await;
        let disabled = router
            .oneshot(request(
                QUERY,
                "localhost",
                true,
                Some("http://localhost:3210"),
            ))
            .await
            .unwrap();
        problem(disabled, StatusCode::SERVICE_UNAVAILABLE, Some("disabled")).await;
    }

    #[tokio::test]
    async fn real_router_rate_limits_evidence_and_preserves_scope_error_body() {
        let router = app(false, false);
        for _ in 0..60 {
            let response = router
                .clone()
                .oneshot(request(QUERY, "localhost", true, None))
                .await
                .unwrap();
            problem(
                response,
                StatusCode::SERVICE_UNAVAILABLE,
                Some("scope-unavailable"),
            )
            .await;
        }
        let rate_limited = router
            .oneshot(request(QUERY, "localhost", true, None))
            .await
            .unwrap();
        problem(rate_limited, StatusCode::TOO_MANY_REQUESTS, None).await;
    }

    #[tokio::test]
    async fn boundary_marks_even_denied_evidence_and_leaves_legacy_cache_policy() {
        let deny = Router::new()
            .route(
                "/change-evidence",
                get(
                    |Extension(deadline): Extension<EvidenceDeadline>| async move {
                        assert!(deadline.0 > Instant::now());
                        StatusCode::FORBIDDEN
                    },
                ),
            )
            .route("/session", get(|| async { StatusCode::FORBIDDEN }));
        let router = Router::new()
            .nest("/api", deny)
            .layer(middleware::from_fn(response_boundary));

        let request = |uri| Request::builder().uri(uri).body(Body::empty()).unwrap();
        let denied = router
            .clone()
            .oneshot(request("/api/change-evidence?repoScope=private"))
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            denied.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let legacy = router
            .oneshot(request("/api/session?legacy=1"))
            .await
            .unwrap();
        assert_eq!(legacy.status(), StatusCode::FORBIDDEN);
        assert!(legacy.headers().get(header::CACHE_CONTROL).is_none());
    }

    /// 0624 item 5a: a **mapping and envelope pin**, not a worker-failure
    /// injection. Every `WorkerError` is turned into its `Problem` and served
    /// behind the real `response_boundary`, so the typed `500
    /// evidence-internal` and `503 storage-busy` responses, their status, body,
    /// `no-store` and content type are pinned. Whether a worker can reach each
    /// variant is not shown here.
    #[tokio::test]
    async fn evidence_problem_responses_cover_every_worker_error() {
        use PassiveReadError as P;
        let unavailable = StatusCode::SERVICE_UNAVAILABLE;
        let internal = StatusCode::INTERNAL_SERVER_ERROR;
        let rows = [
            (WorkerError::Saturated, unavailable, "worker-saturated"),
            (WorkerError::Deadline, unavailable, "request-budget"),
            (WorkerError::Cancelled, unavailable, "request-budget"),
            (WorkerError::TooLarge, unavailable, "request-budget"),
            (WorkerError::Join, internal, "evidence-internal"),
            (WorkerError::Registration, internal, "evidence-internal"),
            (WorkerError::Storage, internal, "evidence-internal"),
            (
                WorkerError::PassiveRead(P::PairNotFound),
                StatusCode::NOT_FOUND,
                "pair-not-found",
            ),
            (
                WorkerError::PassiveRead(P::Uninitialized),
                unavailable,
                "uninitialized",
            ),
            (
                WorkerError::PassiveRead(P::SchemaIncompatible),
                unavailable,
                "schema-incompatible",
            ),
            (
                WorkerError::PassiveRead(P::ScopeUnavailable(ScopeCause::OriginUnset)),
                unavailable,
                "scope-unavailable",
            ),
            (
                WorkerError::PassiveRead(P::StorageBusy),
                unavailable,
                "storage-busy",
            ),
            (
                WorkerError::PassiveRead(P::RequestBudget),
                unavailable,
                "request-budget",
            ),
            (
                WorkerError::PassiveRead(P::Internal),
                internal,
                "evidence-internal",
            ),
        ];
        for (error, status, reason) in rows {
            let router = Router::new()
                .route(
                    PATH,
                    get(move || async move { Problem::from(error).response() }),
                )
                .layer(middleware::from_fn(response_boundary));
            let response = router
                .oneshot(Request::builder().uri(PATH).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{error:?}");
            problem(response, status, Some(reason)).await;
        }
    }

    /// 0624 item 5b: the real `get_change_evidence` with an already elapsed
    /// deadline answers `503 request-budget` (`WorkerGate::try_start`'s early
    /// return). The inner `Extension` overrides the boundary's `now + 3.5 s`.
    #[tokio::test]
    async fn evidence_route_reports_request_budget_when_the_deadline_has_elapsed() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(
                Layout::new(camino::Utf8Path::from_path(dir.path()).unwrap()),
                TOKEN.to_owned(),
                None,
                None,
                None,
            )
            .with_change_evidence(StateDirOrigin::RepositoryLocal, false),
        );
        let routed = |deadline: Instant| {
            Router::new()
                .route(PATH, get(get_change_evidence))
                .with_state(Arc::clone(&state))
                .layer(Extension(EvidenceDeadline(deadline)))
                .layer(middleware::from_fn(response_boundary))
        };
        let send = || {
            Request::builder()
                .uri(format!("{PATH}?{QUERY}"))
                .body(Body::empty())
                .unwrap()
        };

        let elapsed = Instant::now();
        let response = routed(elapsed).oneshot(send()).await.unwrap();
        problem(
            response,
            StatusCode::SERVICE_UNAVAILABLE,
            Some("request-budget"),
        )
        .await;

        // Control: with budget left the same request reaches the worker and
        // is answered with a typed problem carrying some other reason.
        let response = routed(Instant::now() + Duration::from_secs(60))
            .oneshot(send())
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json",
            "{status}"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let reason = body["reasonCode"]
            .as_str()
            .unwrap_or_else(|| panic!("{body}"));
        assert_ne!(reason, "request-budget", "{status} {body}");
    }

    /// 0629: the origin-unset `scope-unavailable` body names its cause and adds no other key.
    #[tokio::test]
    async fn real_router_scope_unavailable_body_names_its_cause() {
        let response = app(false, false)
            .oneshot(request(QUERY, "localhost", true, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(response.into_body(), 512)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["reasonCode"], "scope-unavailable", "{body}");
        assert_eq!(body["causeCode"], "origin-unset", "{body}");
        let mut keys: Vec<&str> = body
            .as_object()
            .expect("problem object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["causeCode", "reasonCode", "status", "title", "type"],
            "{body}"
        );
    }

    /// 0629: a worker whose scoped open fails answers the exact `scope-unavailable` body with
    /// the `scope-open` cause. A non-repository-local state origin fails the open before any
    /// filesystem access, so the cause is fixed on every platform.
    #[tokio::test]
    async fn evidence_route_scope_open_failure_names_its_cause() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(
                Layout::new(camino::Utf8Path::from_path(dir.path()).unwrap()),
                TOKEN.to_owned(),
                None,
                None,
                None,
            )
            .with_change_evidence(StateDirOrigin::EnvironmentOverride, false),
        );
        let response = Router::new()
            .route(PATH, get(get_change_evidence))
            .with_state(Arc::clone(&state))
            .layer(Extension(EvidenceDeadline(
                Instant::now() + Duration::from_secs(60),
            )))
            .layer(middleware::from_fn(response_boundary))
            .oneshot(
                Request::builder()
                    .uri(format!("{PATH}?{QUERY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 512)
            .await
            .unwrap();
        let raw = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            raw,
            r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"scope-unavailable","causeCode":"scope-open"}"#
        );
        assert!(bytes.len() <= 512);
        assert_no_leak(raw);
        assert!(!raw.contains('/') && !raw.contains('\\'), "{raw}");
    }

    /// 0629: every problem body other than `scope-unavailable` is unchanged, byte for byte.
    #[tokio::test]
    async fn evidence_problem_bodies_other_than_scope_unavailable_are_unchanged() {
        let cases = [
            (
                Problem::InvalidQuery,
                StatusCode::BAD_REQUEST,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Bad Request","status":400,"reasonCode":"invalid-query"}"#,
                ),
            ),
            (
                Problem::PairNotFound,
                StatusCode::NOT_FOUND,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Not Found","status":404,"reasonCode":"pair-not-found"}"#,
                ),
            ),
            (
                Problem::Disabled,
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"disabled"}"#,
                ),
            ),
            (
                Problem::Uninitialized,
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"uninitialized"}"#,
                ),
            ),
            (
                Problem::SchemaIncompatible,
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"schema-incompatible"}"#,
                ),
            ),
            (
                Problem::StorageBusy,
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"storage-busy"}"#,
                ),
            ),
            (
                Problem::WorkerSaturated,
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"worker-saturated"}"#,
                ),
            ),
            (
                Problem::RequestBudget,
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Service Unavailable","status":503,"reasonCode":"request-budget"}"#,
                ),
            ),
            (
                Problem::Internal,
                StatusCode::INTERNAL_SERVER_ERROR,
                Cow::Borrowed(
                    r#"{"type":"about:blank","title":"Internal Server Error","status":500,"reasonCode":"evidence-internal"}"#,
                ),
            ),
        ];
        for (problem, status, body) in cases {
            let response = problem.response();
            assert_eq!(response.status(), status, "{body}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/problem+json"
            );
            let bytes = axum::body::to_bytes(response.into_body(), 512)
                .await
                .unwrap();
            assert_eq!(std::str::from_utf8(&bytes).unwrap(), body);
        }
    }

    /// 0629: every cause reaches the response body through the problem mapping and the real
    /// response boundary, with `reasonCode` unchanged.
    #[tokio::test]
    async fn every_scope_cause_reaches_the_response_body() {
        use strum::IntoEnumIterator;
        for cause in ScopeCause::iter() {
            let router = Router::new()
                .route(
                    PATH,
                    get(move || async move {
                        Problem::from(WorkerError::PassiveRead(
                            PassiveReadError::ScopeUnavailable(cause),
                        ))
                        .response()
                    }),
                )
                .layer(middleware::from_fn(response_boundary));
            let response = router
                .oneshot(
                    Request::builder()
                        .uri(format!("{PATH}?{QUERY}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let bytes = axum::body::to_bytes(response.into_body(), 512)
                .await
                .unwrap();
            let raw = std::str::from_utf8(&bytes).unwrap();
            assert_no_leak(raw);
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["reasonCode"], "scope-unavailable", "{cause:?}");
            assert_eq!(body["causeCode"], cause.code(), "{cause:?}");
        }
    }

    /// 0629: the two confirmation reasons map to their dedicated causes; anything else is the
    /// confirmation step's own cause.
    #[test]
    fn confirmation_mappings_pin_their_reasons_and_fallbacks() {
        assert_eq!(
            inventory_scope_cause("inventory-changed"),
            ScopeCause::InventoryChanged
        );
        assert_eq!(
            git_config_scope_cause("git-config-changed"),
            ScopeCause::GitConfigChanged
        );
        for other in [
            "",
            "scope-path-cap",
            "git-config-unobserved",
            "git-config-changed",
        ] {
            assert_eq!(
                inventory_scope_cause(other),
                ScopeCause::InventoryConfirm,
                "{other:?}"
            );
        }
        for other in [
            "",
            "scope-path-cap",
            "git-config-unobserved",
            "inventory-changed",
        ] {
            assert_eq!(
                git_config_scope_cause(other),
                ScopeCause::GitConfigConfirm,
                "{other:?}"
            );
        }
    }

    /// The text of one method of `src`, from its signature to the next method at the same
    /// indentation; the signature must occur exactly once.
    fn method_body<'a>(src: &'a str, signature: &str) -> &'a str {
        assert_eq!(
            src.matches(signature).count(),
            1,
            "{signature} moved or was renamed"
        );
        let start = src.find(signature).expect("signature");
        let rest = &src[start + signature.len()..];
        let end = ["\n    fn ", "\n    pub(crate) fn "]
            .iter()
            .filter_map(|next| rest.find(next))
            .min()
            .unwrap_or(rest.len());
        let body = &rest[..end];
        assert!(!body.trim().is_empty(), "{signature} has an empty body");
        body
    }

    /// 0629: the confirmation reasons mapped above still come from their producers, so a
    /// renamed reason cannot silently turn the mapped causes into fallbacks.
    #[test]
    fn confirmation_reasons_still_come_from_their_producers() {
        let src = include_str!("../../../change_evidence/pack_store.rs");
        assert_eq!(
            method_body(src, "fn confirm(")
                .matches("return Err(\"inventory-changed\");")
                .count(),
            2
        );
        assert_eq!(
            method_body(src, "fn confirm_local_git_config(")
                .matches("return Err(\"git-config-changed\");")
                .count(),
            1
        );
    }
}
