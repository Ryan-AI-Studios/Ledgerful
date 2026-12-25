//! HTTP handlers for the Ledgerful web dashboard.

use crate::commands::helpers::load_ledger_config;
use crate::commands::web::error::WebError;
use crate::commands::web::git_meta::{
    GitMetaCacheEntry, build_git_metadata_map, git_meta_cache_needs_refresh,
};
use crate::commands::web::server::git::{current_user, fetch_changes, fetch_changes_with_pairs};
use crate::commands::web::server::health::{compute_health_score, project_status_from_score};
use crate::commands::web::server::middleware::{origin_is_loopback, record_rate_limit};
use crate::commands::web::server::startup::open_ledger_connection;
use crate::commands::web::state::{AppState, RATE_LIMIT_MAX_KEYS, evaluate_handoff_exchange};
use crate::commands::web::types::{
    AnswersState, AnswersStatus, BoundSnapshot, BoundVerificationCommand, BoundVerificationRun,
    ChangeEvidenceCapability, ChangeResponse, ChangedFileResponse, ChangesListResponse,
    ChangesQuery, ConfigResponse, EmbeddingState, EvidenceKey, HotspotResponse,
    HotspotsQueryParams, LedgerDetailResponse, LedgerEntryResponse, LedgerListQuery,
    LedgerSearchQuery, ProjectResponse, SessionExchangeRequest, SessionExchangeResponse,
    SnapshotResponse, StatusResponse, SyncStatusResponse, UserSession, map_hotspots_to_responses,
};
use crate::config::model::Config;
use crate::git::repo::open_repo;
use crate::impact::hotspots::HotspotQuery;
use crate::impact::packet::Hotspot;
use crate::impact::temporal::GixHistoryProvider;
use crate::ledger::db::LedgerDb;
use crate::ledger::error::LedgerError;

use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use axum::Json;
use axum::extract::{ConnectInfo, Path, Query, State};
#[cfg(all(not(debug_assertions), feature = "embed-spa"))]
use axum::http::HeaderValue;
#[cfg(not(all(not(debug_assertions), feature = "embed-spa")))]
use axum::http::StatusCode;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use miette::{Result, miette};
use serde_json::json;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Auth-fail / general rate-limit window used by the exchange path (mirrors middleware).
const AUTH_FAIL_WINDOW: Duration = Duration::from_secs(60);
const AUTH_FAIL_MAX: usize = 60;

/// `GET /health` — daemon liveness check. Does **not** require auth.
#[utoipa::path(
    get,
    path = "/health",
    operation_id = "getHealth",
    tag = "health",
    responses(
        (status = 200, description = "Daemon is live", body = Object, content_type = "application/json")
    )
)]
pub(crate) async fn health_handler() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

/// `GET /api/session` — current user session.
#[utoipa::path(
    get,
    path = "/api/session",
    operation_id = "getSession",
    tag = "session",
    responses(
        (status = 200, description = "Current session", body = UserSession)
    )
)]
pub(crate) async fn session_handler() -> Result<impl IntoResponse, WebError> {
    let user = current_user();
    let session = UserSession {
        id: user.clone(),
        name: user,
        email: String::new(),
        role: "admin".to_string(),
    };
    Ok(Json(session))
}

/// `POST /api/session/exchange` — bootstrap the SPA from a single-use handoff code.
///
/// Unauthenticated by design (no `Authorization` header): the SPA exchanges the
/// fragment code (`#c=…`) for the long-lived bearer token before any other API
/// call. Still wrapped by outer `host_validation_layer` and `rate_limit_layer`.
///
/// Semantics (track 0090):
/// - Absent / expired handoff → 403 (expired entries are cleared)
/// - Wrong code → 403, recorded on `auth_fail_limiter`, **code not burned**
/// - Match → consume handoff, return `{ "token": "<session>" }`
///
/// Track 0239: if `Origin` is **present** and not loopback → 403. Missing Origin
/// still succeeds (curl / some same-origin clients).
///
/// Never logs the handoff code or session token.
#[utoipa::path(
    post,
    path = "/api/session/exchange",
    operation_id = "exchangeSession",
    tag = "session",
    request_body = SessionExchangeRequest,
    responses(
        (status = 200, description = "Handoff accepted; session bearer token returned", body = SessionExchangeResponse),
        (status = 403, description = "Handoff absent, expired, already consumed, mismatched, or non-loopback Origin"),
        (status = 429, description = "Auth-failure rate limit exceeded")
    )
)]
pub(crate) async fn session_exchange_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SessionExchangeRequest>,
) -> Result<impl IntoResponse, WebError> {
    if let Some(origin) = headers.get(header::ORIGIN)
        && !origin_is_loopback(origin)
    {
        return Err(WebError::Forbidden);
    }

    let ip = addr.ip();
    let path = "/api/session/exchange".to_string();

    let mut slot = state.handoff.lock().await;
    let outcome = evaluate_handoff_exchange(&mut slot, &body.code, Instant::now());
    drop(slot);

    match outcome {
        crate::commands::web::state::HandoffExchangeOutcome::Matched => {
            Ok(Json(SessionExchangeResponse {
                token: state.token.clone(),
            }))
        }
        crate::commands::web::state::HandoffExchangeOutcome::Denied { record_auth_fail } => {
            if record_auth_fail {
                let now = Instant::now();
                let mut map = state.auth_fail_limiter.lock().await;
                // Same budget as token_layer; may return 429 when saturated.
                record_rate_limit(
                    &mut map,
                    ip,
                    path,
                    now,
                    RATE_LIMIT_MAX_KEYS,
                    AUTH_FAIL_WINDOW,
                    AUTH_FAIL_MAX,
                )?;
            }
            Err(WebError::Forbidden)
        }
    }
}

/// `GET /api/snapshot` — summary metrics + recent change feed.
#[utoipa::path(
    get,
    path = "/api/snapshot",
    operation_id = "getSnapshot",
    tag = "snapshot",
    responses(
        (status = 200, description = "Project snapshot", body = SnapshotResponse)
    )
)]
pub(crate) async fn snapshot_handler(
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, WebError> {
    let layout = state.layout.clone();
    let git_meta_cache = state.git_meta_cache.clone();
    let snapshot = tokio::task::spawn_blocking(move || compute_snapshot(&layout, &git_meta_cache))
        .await
        .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?
        .unwrap_or_else(|e| {
            tracing::warn!("Failed to compute snapshot: {}", e);
            empty_snapshot(&state.layout)
        });

    Ok(Json(snapshot))
}

pub(crate) fn empty_snapshot(layout: &Layout) -> SnapshotResponse {
    SnapshotResponse {
        project_id: layout.get_project_id(),
        overall_risk: "low".to_string(),
        pending_transactions: 0,
        unaudited_drift: 0,
        indexed_documents: 0,
        graph_nodes: 0,
        graph_edges: 0,
        last_audit: None,
        top_hotspots: Vec::new(),
        recent_changes: Vec::new(),
    }
}

pub(crate) fn compute_snapshot(
    layout: &Layout,
    git_meta_cache: &Mutex<GitMetaCacheEntry>,
) -> Result<SnapshotResponse> {
    let pending_transactions = count_pending_transactions(layout).unwrap_or(0);
    let unaudited_drift = count_unaudited_transactions(layout).unwrap_or(0);
    let indexed_documents = count_indexed_documents(layout);

    let recent_changes: Vec<ChangeResponse> = fetch_changes(layout, 7, false)
        .unwrap_or_default()
        .into_iter()
        .take(10)
        .collect();

    let top_hotspots: Vec<HotspotResponse> =
        match fetch_hotspots_response(layout, Some(10), None, git_meta_cache) {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("Failed to fetch hotspots for /api/snapshot: {}", e);
                Vec::new()
            }
        };

    let overall_risk = if unaudited_drift > 0 || pending_transactions > 5 {
        "high"
    } else if pending_transactions > 0 {
        "medium"
    } else {
        "low"
    };

    Ok(SnapshotResponse {
        project_id: layout.get_project_id(),
        overall_risk: overall_risk.to_string(),
        pending_transactions,
        unaudited_drift,
        indexed_documents,
        graph_nodes: 0,
        graph_edges: 0,
        last_audit: None,
        top_hotspots,
        recent_changes,
    })
}

fn count_indexed_documents(layout: &Layout) -> usize {
    layout
        .search_index_dir()
        .read_dir()
        .map(|entries| entries.filter_map(|e| e.ok()).count())
        .unwrap_or(0)
}

/// `GET /api/status` — overall daemon / project health.
///
/// **Intentional divergence:** this endpoint returns a bare `StatusResponse`
/// rather than the standard `WithSource<T>` wrapper used by dashboard data
/// surfaces. Status is a health surface; surfacing daemon failures directly is
/// more useful than substituting mock data. This is deferred item #30, now
/// documented in `coordination.md` §4.8.
#[utoipa::path(
    get,
    path = "/api/status",
    operation_id = "getStatus",
    tag = "status",
    responses(
        (status = 200, description = "Daemon status", body = StatusResponse)
    )
)]
pub(crate) async fn status_handler(
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, WebError> {
    let layout = state.layout.clone();
    let status = tokio::task::spawn_blocking(move || compute_status(&layout))
        .await
        .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?
        .map_err(|e| WebError::Internal(format!("Failed to compute status: {}", e)))?;
    Ok(Json(status))
}

fn compute_status(layout: &Layout) -> Result<StatusResponse> {
    let pending_transactions = count_pending_transactions(layout)?;
    let unaudited_drift = count_unaudited_transactions(layout)?;
    let config = load_ledger_config(layout)
        .unwrap_or_else(|_| crate::config::load::config_of_machine_alone(layout));

    let index_ready = layout
        .search_index_dir()
        .read_dir()
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    let graph_ready = layout.state_subdir().join("ledger.cozo").exists();
    let is_demo = layout.root.join(".ledgerful").join("DEMO_MARKER").exists();

    let embedding_url = crate::embed::client::embedding_endpoint_url(&config.local_model);
    let embedding_model_reachable = model_reachable(embedding_url);
    let embedding_state = match embedding_url {
        None => EmbeddingState::NotSet,
        Some(_) if embedding_model_reachable => EmbeddingState::Reachable,
        Some(_) => EmbeddingState::Unreachable,
    };

    Ok(StatusResponse {
        index_ready,
        graph_ready,
        pending_transactions,
        unaudited_drift,
        embedding_model_reachable,
        completion_model_reachable: model_reachable(
            config
                .local_model
                .generation_url
                .as_deref()
                .filter(|url| !url.trim().is_empty())
                .or_else(|| config.local_model.base_url.as_str().non_empty()),
        ),
        is_demo,
        answers: answers_status(&config, &|name| std::env::var(name).ok(), &|name| {
            crate::config::model::dotenv_key(name)
        }),
        embedding_state,
    })
}

/// The same answer as `ledgerful doctor` gives, as data (0774).
fn answers_status(
    config: &crate::config::model::Config,
    env_reader: &dyn Fn(&str) -> Option<String>,
    dotenv_reader: &dyn Fn(&str) -> Option<String>,
) -> AnswersStatus {
    use crate::commands::ask::{AnswersFrom, answers_from, listed_name, listed_providers};
    let status = |state, name: Option<String>| AnswersStatus {
        state,
        name,
        key_missing: false,
    };
    if let Some((default, backup)) = crate::local_model::client::backup_names() {
        return status(AnswersState::Listed, Some(format!("{default}; {backup}")));
    }
    if let Some(entries) = listed_providers(config) {
        let names: Vec<String> = entries.iter().map(|e| listed_name(config, e)).collect();
        return status(AnswersState::Listed, Some(names.join("; ")));
    }
    match answers_from(config, env_reader, dotenv_reader) {
        AnswersFrom::Off => status(AnswersState::Off, None),
        AnswersFrom::Nothing => status(AnswersState::NotSet, None),
        AnswersFrom::Local => status(AnswersState::Local, None),
        AnswersFrom::Cloud { provider, ready } => AnswersStatus {
            state: AnswersState::Cloud,
            name: Some(provider.display_name().to_string()),
            key_missing: !ready,
        },
    }
}

fn model_reachable(url: Option<&str>) -> bool {
    match url {
        // 0614 D2: refused (offline) reports not reachable, with no socket.
        Some(u) if !u.is_empty() => crate::local_model::egress::authorize(
            &crate::local_model::egress::ModelTarget::model(u, "Local model server"),
        )
        .is_ok_and(|target| target.probe(std::time::Duration::from_millis(500))),
        // No model set, or models off: there is nothing to reach.
        _ => false,
    }
}

trait NonEmptyStr {
    fn non_empty(&self) -> Option<&str>;
}

impl NonEmptyStr for str {
    fn non_empty(&self) -> Option<&str> {
        if self.is_empty() { None } else { Some(self) }
    }
}

pub(crate) fn count_pending_transactions(layout: &Layout) -> Result<usize> {
    let (pending, _) = drift_status(layout)?;
    Ok(pending)
}

pub(crate) fn count_unaudited_transactions(layout: &Layout) -> Result<usize> {
    let (_, unaudited) = drift_status(layout)?;
    Ok(unaudited)
}

fn drift_status(layout: &Layout) -> Result<(usize, usize)> {
    let db_path = layout.state_subdir().join("ledger.db");
    if !db_path.exists() {
        return Ok((0, 0));
    }

    let conn = open_ledger_connection(db_path.as_std_path())?;
    let db = LedgerDb::new(&conn);
    db.drift_status_counts()
        .map_err(|e| miette!("Failed to query drift status: {}", e))
}

pub(super) fn safe_discovery_label(label: Option<&str>) -> String {
    label
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.trim() == *s
                && !s.bytes().all(|b| b == b'.')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'-' | b'_'))
        })
        .unwrap_or("Local repository")
        .to_owned()
}

// All evidence probes share the daemon's two-worker gate. Legacy handlers remain
// available when this optional lane is saturated or reaches its deadline.
async fn discovery(
    state: &AppState,
    pairs: Vec<Option<(gix::ObjectId, gix::ObjectId)>>,
) -> (ChangeEvidenceCapability, Vec<Option<EvidenceKey>>) {
    fn unavailable(status: &str, reason: Option<&str>) -> ChangeEvidenceCapability {
        ChangeEvidenceCapability {
            schema_version: 1,
            status: status.into(),
            reason_code: reason.map(str::to_owned),
            repo_scope: None,
            display_name: None,
        }
    }
    if state.change_evidence_disabled {
        return (unavailable("disabled", None), Vec::new());
    }
    let Some(origin) = state.change_evidence_origin else {
        return (
            unavailable("incompatible", Some("scope-unavailable")),
            Vec::new(),
        );
    };
    let layout = state.layout.clone();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(3500);
    let worker = state
        .change_evidence_workers
        .try_start(deadline, move |worker| {
            use crate::change_evidence::{
                buffer::MemoryBudget,
                http_worker::{DetachedResponse, WorkerError},
                pack_store::{
                    Observation,
                    passive_db::{PassiveReadError, PassiveRequest},
                },
            };
            let memory = MemoryBudget::new(32 * 1024 * 1024);
            let read_bytes = std::sync::atomic::AtomicUsize::new(64 * 1024 * 1024);
            let mut observation = match Observation::open_scoped_passive(
                &layout,
                origin,
                worker.deadline(),
                worker.interrupted(),
                &read_bytes,
                2_000_000,
                &memory,
            ) {
                Ok(o) => o,
                Err(_) => {
                    return DetachedResponse::new(
                        serde_json::to_vec(&(
                            unavailable("incompatible", Some("scope-unavailable")),
                            Vec::<Option<EvidenceKey>>::new(),
                        ))
                        .map_err(|_| WorkerError::Storage)?,
                    );
                }
            };
            let result = observation
                .observe_local_git_config()
                .map(|_| ())
                .map_err(|_| {
                    PassiveReadError::ScopeUnavailable(
                        crate::change_evidence::pack_store::passive_db::ScopeCause::GitConfigObserve,
                    )
                })
                .and_then(|()| {
                    observation.read_passive_evidence(
                        &layout,
                        origin,
                        &worker,
                        PassiveRequest::Scope,
                    )
                });
            let (capability, keys) = match result {
                Ok(read) => {
                    let canonical = std::fs::canonicalize(layout.root.as_std_path()).ok();
                    let label = safe_discovery_label(
                        canonical
                            .as_deref()
                            .and_then(|p| p.file_name())
                            .and_then(|n| n.to_str()),
                    );
                    let scope = read.scope.to_string();
                    let keys: Vec<Option<EvidenceKey>> = pairs
                        .into_iter()
                        .map(|pair| {
                            pair.and_then(|(head, base)| {
                                observation.observe_commit_pair(head, base).ok().map(|_| {
                                    EvidenceKey {
                                        repo_scope: scope.clone(),
                                        head: head.to_string(),
                                        base: base.to_string(),
                                    }
                                })
                            })
                        })
                        .collect();
                    if observation.confirm_pack_inventory().is_err()
                        || observation.confirm_local_git_config().is_err()
                        || observation
                            .read_passive_evidence(
                                &layout,
                                origin,
                                &worker,
                                PassiveRequest::Scope,
                            )
                            .map(|r| r.scope.to_string())
                            .ok()
                            .as_deref()
                            != Some(scope.as_str())
                    {
                        return DetachedResponse::new(
                            serde_json::to_vec(&(
                                unavailable("incompatible", Some("scope-unavailable")),
                                Vec::<Option<EvidenceKey>>::new(),
                            ))
                            .map_err(|_| WorkerError::Storage)?,
                        );
                    }
                    (
                        ChangeEvidenceCapability {
                            schema_version: 1,
                            status: "ready".into(),
                            reason_code: None,
                            repo_scope: Some(scope),
                            display_name: Some(label),
                        },
                        keys,
                    )
                }
                Err(error) => {
                    let (status, reason) = match error {
                        PassiveReadError::Uninitialized => ("uninitialized", Some("uninitialized")),
                        PassiveReadError::SchemaIncompatible => {
                            ("incompatible", Some("schema-incompatible"))
                        }
                        PassiveReadError::StorageBusy => ("incompatible", Some("storage-busy")),
                        PassiveReadError::RequestBudget => ("incompatible", Some("request-budget")),
                        _ => ("incompatible", Some("scope-unavailable")),
                    };
                    (unavailable(status, reason), Vec::new())
                }
            };
            DetachedResponse::new(
                serde_json::to_vec(&(capability, keys)).map_err(|_| WorkerError::Storage)?,
            )
        });
    match worker {
        Ok(worker) => match worker
            .wait()
            .await
            .ok()
            .and_then(|r| serde_json::from_slice(&r.into_bytes()).ok())
        {
            Some(result) => result,
            None => (
                unavailable("incompatible", Some("request-budget")),
                Vec::new(),
            ),
        },
        Err(_) => (
            unavailable("incompatible", Some("worker-saturated")),
            Vec::new(),
        ),
    }
}

/// `GET /api/projects` — project list (local + discovered siblings).
#[utoipa::path(
    get,
    path = "/api/projects",
    operation_id = "getProjects",
    tag = "projects",
    responses(
        (status = 200, description = "Project list", body = [ProjectResponse])
    )
)]
pub(crate) async fn projects_handler(
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, WebError> {
    let (capability, _) = discovery(&state, Vec::new()).await;
    let layout = state.layout.clone();
    let projects = tokio::task::spawn_blocking(move || {
        let (health_score, last_scan_at) = compute_health_score(&layout);
        let status = project_status_from_score(health_score).to_string();

        let mut projects = Vec::new();
        projects.push(ProjectResponse {
            id: layout.get_project_id(),
            name: layout
                .root
                .file_name()
                .map_or_else(|| "unknown".to_string(), |n| n.to_string()),
            path: layout.root.to_string(),
            status,
            last_scan_at,
            health_score,
            validation_warnings: Vec::new(),
            change_evidence: Some(capability),
        });

        // Optionally discover sibling projects via federation. The scan is bounded
        // and failures are ignored so this read-only endpoint never fails because
        // of slow or broken sibling discovery. Thread the user's federation config
        // (exclusions/budget) so the web path honors the same reliability controls
        // as the CLI path; defaults preserve behavior when no config is present.
        let fed_config = load_ledger_config(&layout)
            .map(|c| c.federation)
            .unwrap_or_default();
        let scanner = crate::federated::scanner::FederatedScanner::new(layout.root.clone())
            .with_limit(5)
            .with_federation_config(&fed_config);
        if let Ok((siblings, _warnings)) = scanner.scan_siblings() {
            for (path, schema, validation_warnings) in siblings {
                // 0184-B: display name = folder basename; id stays schema.repo_name.
                let display_name = crate::federated::links::path_basename(path.as_str());
                projects.push(ProjectResponse {
                    id: schema.repo_name,
                    name: display_name,
                    path: path.to_string(),
                    status: "unknown".to_string(),
                    last_scan_at: None,
                    health_score: 0,
                    validation_warnings,
                    change_evidence: None,
                });
            }
        }
        projects
    })
    .await
    .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?;

    Ok(Json(projects))
}

/// `GET /api/sync/status` — local M0 sync state.
///
/// **Feature gate:** the route is **always registered**.
/// When built **with** `sync`, the handler reads `SyncState` from the ledger
/// DB and returns real sync metadata. When built **without** `sync`, it
/// returns a `501 Not Implemented` — the schema documents the route, and the
/// runtime honors it: no documented-but-unserved route, no dangling handler.
#[utoipa::path(
    get,
    path = "/api/sync/status",
    operation_id = "getSyncStatus",
    tag = "sync",
    responses(
        (status = 200, description = "Local sync state", body = SyncStatusResponse),
        (status = 501, description = "Sync feature not enabled in this build — rebuild with --features sync", body = crate::commands::web::error::ProblemDetail, content_type = "application/problem+json")
    )
)]
pub(crate) async fn sync_status_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Response, WebError> {
    #[cfg(feature = "sync")]
    {
        sync_status_impl(state).await.map(|r| r.into_response())
    }
    #[cfg(not(feature = "sync"))]
    {
        let _ = state;
        Err(WebError::NotImplemented("The sync feature is not enabled in this build. Rebuild with --features sync to use /api/sync/status.".to_string()))
    }
}

/// Sync-enabled implementation: reads `SyncState` from the ledger DB.
#[cfg(feature = "sync")]
async fn sync_status_impl(state: Arc<AppState>) -> Result<Json<SyncStatusResponse>, WebError> {
    let layout = state.layout.clone();
    let status = tokio::task::spawn_blocking(move || {
        let db_path = layout.state_subdir().join("ledger.db");
        if !db_path.exists() {
            return empty_sync_status();
        }

        let storage = match StorageManager::open_read_only_sqlite_only(&layout) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(
                    "/api/sync/status: cannot open read-only storage for sync state: {}",
                    e
                );
                return empty_sync_status();
            }
        };
        let conn = storage.get_connection();
        match crate::sync::state::SyncState::load(conn) {
            Ok(Some(sync_state)) => SyncStatusResponse {
                device_id: if sync_state.device_id.is_empty() {
                    None
                } else {
                    Some(sync_state.device_id)
                },
                last_extract_at: hlc_to_iso8601(sync_state.last_extract_hlc.as_ref()),
                last_apply_at: hlc_to_iso8601(sync_state.last_apply_hlc.as_ref()),
                last_run_at: sync_state.last_run_at.map(|dt| dt.to_rfc3339()),
            },
            Ok(None) => empty_sync_status(),
            Err(e) => {
                tracing::warn!("/api/sync/status: SyncState::load failed: {}", e);
                empty_sync_status()
            }
        }
    })
    .await
    .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?;

    Ok(Json(status))
}

#[cfg(feature = "sync")]
fn empty_sync_status() -> SyncStatusResponse {
    SyncStatusResponse {
        device_id: None,
        last_extract_at: None,
        last_apply_at: None,
        last_run_at: None,
    }
}

#[cfg(feature = "sync")]
fn hlc_to_iso8601(hlc: Option<&crate::sync::hlc::HLC>) -> Option<String> {
    let hlc = hlc?;
    let ms = hlc.physical_ms;
    if ms == 0 {
        return None;
    }
    let secs = i64::try_from(ms / 1000).ok()?;
    let nsecs = u32::try_from((ms % 1000) * 1_000_000).ok()?;
    chrono::DateTime::from_timestamp(secs, nsecs).map(|dt| dt.to_rfc3339())
}

/// `GET /api/ledger` — transaction table, paginated.
#[utoipa::path(
    get,
    path = "/api/ledger",
    operation_id = "listLedger",
    tag = "ledger",
    params(LedgerListQuery),
    responses(
        (status = 200, description = "Ledger entries", body = [LedgerEntryResponse])
    )
)]
pub(crate) async fn ledger_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<LedgerListQuery>,
) -> Result<impl IntoResponse, WebError> {
    let layout = state.layout.clone();
    let category = params.category.clone();
    let limit = params.limit;
    let offset = params.offset.unwrap_or(0);
    let entries = tokio::task::spawn_blocking(move || {
        fetch_ledger_entries(&layout, category.as_deref(), limit, offset)
    })
    .await
    .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?
    .map_err(|e| WebError::Internal(format!("Failed to fetch ledger entries: {}", e)))?;
    Ok(Json(entries))
}

fn fetch_ledger_entries(
    layout: &Layout,
    category: Option<&str>,
    limit: Option<usize>,
    offset: usize,
) -> Result<Vec<LedgerEntryResponse>> {
    let db_path = layout.state_subdir().join("ledger.db");
    if !db_path.exists() {
        return Ok(Vec::new());
    }

    let conn = open_ledger_connection(db_path.as_std_path())?;
    let db = LedgerDb::new(&conn);
    let entries = db
        .get_committed_ledger_entries_paginated(category, limit.unwrap_or(1000), offset)
        .map_err(|e| miette!("Failed to query ledger entries: {}", e))?;

    Ok(entries.into_iter().map(LedgerEntryResponse::from).collect())
}

/// `GET /api/ledger/{tx_id}` — single transaction detail.
#[utoipa::path(
    get,
    path = "/api/ledger/{tx_id}",
    operation_id = "getLedgerDetail",
    tag = "ledger",
    params(
        ("tx_id" = String, Path, description = "Transaction ID")
    ),
    responses(
        (status = 200, description = "Ledger entry detail", body = LedgerDetailResponse),
        (status = 404, description = "Transaction not found")
    )
)]
pub(crate) async fn ledger_tx_handler(
    State(state): State<Arc<AppState>>,
    Path(tx_id): Path<String>,
) -> Result<impl IntoResponse, WebError> {
    let layout = state.layout.clone();
    let entry = tokio::task::spawn_blocking(move || fetch_ledger_entry(&layout, &tx_id))
        .await
        .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?
        .map_err(|e| WebError::Internal(format!("Failed to fetch ledger entry: {}", e)))?;

    match entry {
        Some(e) => Ok(Json(e)),
        None => Err(WebError::NotFound),
    }
}

fn fetch_ledger_entry(layout: &Layout, tx_id: &str) -> Result<Option<LedgerDetailResponse>> {
    let db_path = layout.state_subdir().join("ledger.db");
    if !db_path.exists() {
        return Ok(None);
    }

    let conn = open_ledger_connection(db_path.as_std_path())?;
    let db = LedgerDb::new(&conn);
    let entries = db
        .get_ledger_entries_for_tx(tx_id)
        .map_err(|e| miette!("Failed to query ledger entry: {}", e))?;

    let base = match entries.into_iter().next() {
        Some(e) => LedgerEntryResponse::from(e),
        None => return Ok(None),
    };

    // Enrich with files, hotspots_crossed, tests_run, flakes
    let files = match fetch_changed_files(&conn, tx_id) {
        Ok(files) => files,
        Err(e) => {
            tracing::warn!("Failed to fetch changed files for tx {}: {}", tx_id, e);
            Vec::new()
        }
    };
    let hotspots_crossed = count_hotspots_crossed(&conn, &files).unwrap_or_else(|e| {
        tracing::warn!("Failed to count hotspots crossed for tx {}: {}", tx_id, e);
        0
    });
    let (tests_run, flakes) = fetch_verification_stats(&conn, tx_id)
        .map_err(|e| miette!("Failed to fetch verification stats for tx {tx_id}: {e}"))?;
    let (bound_runs, bound_snapshot) = fetch_bound_verification(&conn, layout, tx_id)?;

    Ok(Some(LedgerDetailResponse {
        base,
        files,
        hotspots_crossed,
        tests_run,
        flakes,
        bound_runs,
        bound_snapshot,
    }))
}

struct BoundRunRow {
    run_id: i64,
    timestamp: String,
    overall_pass: bool,
    plan_json: Option<String>,
}

struct BoundCommandRow {
    run_id: i64,
    command: String,
    exit_code: i64,
    duration_ms: i64,
}

/// Load bound runs for `tx_id`. SQL stays in this handler.
///
/// A verification-table error is returned. History parse failure is not: the
/// snapshot head is unknown and the file is left in place.
fn fetch_bound_verification(
    conn: &rusqlite::Connection,
    layout: &Layout,
    tx_id: &str,
) -> Result<(Vec<BoundVerificationRun>, Option<BoundSnapshot>)> {
    let runs = query_bound_runs(conn, tx_id)?;
    if runs.is_empty() {
        return Ok((Vec::new(), None));
    }
    let commands = query_bound_commands(conn, tx_id)?;
    let mut bound_runs = Vec::with_capacity(runs.len());
    for run in &runs {
        let mut run_commands = Vec::new();
        for command in &commands {
            if command.run_id != run.run_id {
                continue;
            }
            run_commands.push(BoundVerificationCommand {
                command: command.command.clone(),
                exit_code: command.exit_code,
                duration_ms: command.duration_ms,
            });
        }
        bound_runs.push(BoundVerificationRun {
            run_id: run.run_id,
            run_timestamp: run.timestamp.clone(),
            overall_pass: run.overall_pass,
            stale: crate::commands::web::api::handlers::is_stale_timestamp(
                &run.timestamp,
                crate::commands::web::api::handlers::STALE_VERIFY_THRESHOLD_SECS,
            ),
            partial: partial_flag(run.plan_json.as_deref(), run_commands.len()),
            commands: run_commands,
        });
    }
    let snapshot = bound_runs.last().map(|run| {
        let (head, head_status) = history_head_for_run(layout, tx_id, &run.run_timestamp);
        BoundSnapshot {
            run_timestamp: run.run_timestamp.clone(),
            head,
            head_status,
        }
    });
    Ok((bound_runs, snapshot))
}

fn query_bound_runs(conn: &rusqlite::Connection, tx_id: &str) -> Result<Vec<BoundRunRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, timestamp, overall_pass, plan_json
             FROM verification_runs
             WHERE tx_id IS NOT NULL AND TRIM(tx_id) != '' AND TRIM(tx_id) = TRIM(?1)
             ORDER BY id ASC",
        )
        .map_err(|e| miette!("Failed to query bound verification runs: {e}"))?;
    let rows = stmt
        .query_map(rusqlite::params![tx_id], |row| {
            let overall: i64 = row.get(2)?;
            Ok(BoundRunRow {
                run_id: row.get(0)?,
                timestamp: row.get(1)?,
                overall_pass: overall != 0,
                plan_json: row.get(3)?,
            })
        })
        .map_err(|e| miette!("Failed to read bound verification runs: {e}"))?;
    let mut runs = Vec::new();
    for row in rows {
        runs.push(row.map_err(|e| miette!("Failed to read a bound verification run: {e}"))?);
    }
    Ok(runs)
}

fn query_bound_commands(conn: &rusqlite::Connection, tx_id: &str) -> Result<Vec<BoundCommandRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT res.run_id, res.command, res.exit_code, res.duration_ms
             FROM verification_results res
             INNER JOIN verification_runs r ON r.id = res.run_id
             WHERE r.tx_id IS NOT NULL AND TRIM(r.tx_id) != '' AND TRIM(r.tx_id) = TRIM(?1)
             ORDER BY res.command ASC, res.rowid ASC",
        )
        .map_err(|e| miette!("Failed to query bound verification commands: {e}"))?;
    let rows = stmt
        .query_map(rusqlite::params![tx_id], |row| {
            Ok(BoundCommandRow {
                run_id: row.get(0)?,
                command: row.get(1)?,
                exit_code: row.get(2)?,
                duration_ms: row.get(3)?,
            })
        })
        .map_err(|e| miette!("Failed to read bound verification commands: {e}"))?;
    let mut commands = Vec::new();
    for row in rows {
        commands
            .push(row.map_err(|e| miette!("Failed to read a bound verification command: {e}"))?);
    }
    Ok(commands)
}

/// `false` for SQL NULL and for an equal step/result count.
/// `true` when the parsed plan is longer than the result list.
/// `null` when the JSON does not parse, or the plan has fewer steps than results.
fn partial_flag(plan_json: Option<&str>, result_count: usize) -> Option<bool> {
    let Some(raw) = plan_json else {
        return Some(false);
    };
    match serde_json::from_str::<crate::verify::plan::VerificationPlan>(raw) {
        Ok(plan) => {
            let steps = plan.steps.len();
            if steps > result_count {
                Some(true)
            } else if steps == result_count {
                Some(false)
            } else {
                None
            }
        }
        Err(_) => None,
    }
}

fn history_head_for_run(
    layout: &Layout,
    tx_id: &str,
    run_timestamp: &str,
) -> (Option<String>, String) {
    let history_path = layout
        .reports_dir()
        .join(crate::verify::results::VERIFY_HISTORY);
    if !history_path.exists() {
        return (None, "unknown".to_string());
    }
    let content = match std::fs::read_to_string(&history_path) {
        Ok(content) => content,
        Err(err) => {
            tracing::warn!(
                "failed to read verify history at {}: {}; leaving the file unchanged",
                history_path,
                err
            );
            return (None, "unknown".to_string());
        }
    };
    match crate::verify::results::parse_verify_history(&content) {
        Ok(records) => {
            let matched = records.iter().rev().find(|record| {
                record.tx_id.as_deref() == Some(tx_id) && record.timestamp == run_timestamp
            });
            match matched.and_then(|record| record.head.as_deref()) {
                Some(head) if !head.is_empty() => (Some(head.to_string()), "recorded".to_string()),
                _ => (None, "unknown".to_string()),
            }
        }
        Err(err) => {
            tracing::warn!(
                "failed to parse verify history at {}: {}; leaving the file unchanged",
                history_path,
                err
            );
            (None, "unknown".to_string())
        }
    }
}

/// Fetch the list of files changed by a transaction, joined via the
/// canonical `transactions.snapshot_id -> snapshots.id -> changed_files.snapshot_id`
/// path (the same path used by `TransactionManager::get_transaction_files`
/// at `src/ledger/transaction.rs:894-908`).
fn fetch_changed_files(
    conn: &rusqlite::Connection,
    tx_id: &str,
) -> Result<Vec<ChangedFileResponse>, LedgerError> {
    let mut stmt = conn
        .prepare(
            "SELECT cf.path, cf.additions, cf.deletions, cf.is_binary
             FROM changed_files cf
             WHERE cf.snapshot_id = (
                 SELECT snapshot_id FROM transactions WHERE tx_id = ?1
             )",
        )
        .map_err(LedgerError::from)?;

    let rows = stmt
        .query_map(rusqlite::params![tx_id], |row| {
            let is_binary_val: i64 = row.get(3).unwrap_or(0);
            Ok(ChangedFileResponse {
                path: row.get(0)?,
                additions: row.get(1)?,
                deletions: row.get(2)?,
                is_binary: is_binary_val != 0,
            })
        })
        .map_err(LedgerError::from)?;

    let mut files = Vec::new();
    for row in rows {
        files.push(row?);
    }
    Ok(files)
}

/// Count the number of changed files that also appear in the most recent
/// `hotspot_history` snapshot.
fn count_hotspots_crossed(
    conn: &rusqlite::Connection,
    files: &[ChangedFileResponse],
) -> Result<usize, LedgerError> {
    if files.is_empty() {
        return Ok(0);
    }

    let mut stmt = conn
        .prepare(
            "SELECT file_path FROM hotspot_history \
             WHERE timestamp = (SELECT MAX(timestamp) FROM hotspot_history)",
        )
        .map_err(LedgerError::from)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(LedgerError::from)?;
    let mut hotspot_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    for path in rows.flatten() {
        hotspot_paths.insert(path);
    }

    let crossed = files
        .iter()
        .filter(|f| hotspot_paths.contains(&f.path))
        .count();
    Ok(crossed)
}

/// Fetch the `tests_run` and `flakes` counts for a transaction, joined
/// via the new `tx_id` column introduced by migration m45.
fn fetch_verification_stats(
    conn: &rusqlite::Connection,
    tx_id: &str,
) -> Result<(usize, usize), LedgerError> {
    let mut stmt = conn
        .prepare(
            "SELECT
                COALESCE((SELECT COUNT(*) FROM verification_results WHERE tx_id = ?1), 0)
                  AS tests_run,
                COALESCE((SELECT COUNT(*) FROM verification_runs
                          WHERE tx_id = ?1 AND overall_pass = 0), 0)
                  AS flakes
             ",
        )
        .map_err(LedgerError::from)?;

    let result = stmt
        .query_row(rusqlite::params![tx_id], |row| {
            let tests_run: i64 = row.get(0)?;
            let flakes: i64 = row.get(1)?;
            Ok((tests_run as usize, flakes as usize))
        })
        .map_err(LedgerError::from)?;

    Ok(result)
}

/// `GET /api/ledger/search` — full-text search over ledger entries.
#[utoipa::path(
    get,
    path = "/api/ledger/search",
    operation_id = "searchLedger",
    tag = "ledger",
    params(LedgerSearchQuery),
    responses(
        (status = 200, description = "Matching ledger entries", body = [LedgerEntryResponse]),
        (status = 400, description = "Missing search query")
    )
)]
pub(crate) async fn ledger_search_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<LedgerSearchQuery>,
) -> Result<impl IntoResponse, WebError> {
    let query = match params.q {
        Some(q) if !q.is_empty() => q,
        _ => {
            return Err(WebError::BadRequest(
                "Missing search query parameter 'q'".to_string(),
            ));
        }
    };

    let layout = state.layout.clone();
    let include_rollback = params.include_rollback.unwrap_or(false);
    let entries = tokio::task::spawn_blocking(move || {
        search_ledger_entries(
            &layout,
            &query,
            params.days,
            params.limit,
            params.offset.unwrap_or(0),
            include_rollback,
        )
    })
    .await
    .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?
    .map_err(|e| WebError::Internal(format!("Failed to search ledger: {}", e)))?;
    Ok(Json(entries))
}

fn search_ledger_entries(
    layout: &Layout,
    query: &str,
    days: Option<u64>,
    limit: Option<usize>,
    offset: usize,
    include_rollback: bool,
) -> Result<Vec<LedgerEntryResponse>> {
    let db_path = layout.state_subdir().join("ledger.db");
    if !db_path.exists() {
        return Ok(Vec::new());
    }

    let conn = open_ledger_connection(db_path.as_std_path())?;
    let db = LedgerDb::new(&conn);
    let entries = db
        .search_ledger(query, None, days, false, limit, offset, include_rollback)
        .map_err(|e| miette!("Failed to search ledger entries: {}", e))?;
    Ok(entries.into_iter().map(LedgerEntryResponse::from).collect())
}

/// `GET /api/changes` — recent changes (working tree + commits).
#[utoipa::path(
    get,
    path = "/api/changes",
    operation_id = "listChanges",
    tag = "changes",
    params(ChangesQuery),
    responses(
        (status = 200, description = "Recent changes", body = [ChangesListResponse])
    )
)]
pub(crate) async fn changes_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<ChangesQuery>,
) -> Result<impl IntoResponse, WebError> {
    let layout = state.layout.clone();
    let days = params.days.unwrap_or(7);
    let include_working_tree = params.working_tree.unwrap_or(true);
    let changes = tokio::task::spawn_blocking(move || {
        fetch_changes_with_pairs(&layout, days, include_working_tree)
    })
    .await
    .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?
    .map_err(|e| WebError::Internal(format!("Failed to fetch changes: {}", e)))?;
    let pairs = changes.iter().map(|(_, pair)| *pair).collect();
    let (_, keys) = discovery(&state, pairs).await;
    let mut keys = keys.into_iter();
    let changes: Vec<ChangesListResponse> = changes
        .into_iter()
        .map(|(change, _)| ChangesListResponse {
            change,
            evidence_key: keys.next().flatten(),
        })
        .collect();
    Ok(Json(changes))
}

/// `GET /api/hotspots` — hotspot rankings.
#[utoipa::path(
    get,
    path = "/api/hotspots",
    operation_id = "listHotspots",
    tag = "hotspots",
    params(HotspotsQueryParams),
    responses(
        (status = 200, description = "Hotspot rankings", body = [HotspotResponse])
    )
)]
pub(crate) async fn hotspots_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HotspotsQueryParams>,
) -> Result<impl IntoResponse, WebError> {
    let layout = state.layout.clone();
    let cache = state.git_meta_cache.clone();
    let responses = tokio::task::spawn_blocking(move || {
        fetch_hotspots_response(&layout, params.limit, params.days, &cache)
    })
    .await
    .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?
    .map_err(|e| WebError::Internal(format!("Failed to calculate hotspots: {}", e)))?;
    Ok(Json(responses))
}

fn fetch_hotspots(
    layout: &Layout,
    limit: Option<usize>,
    days: Option<u64>,
) -> Result<Vec<Hotspot>> {
    let repo = match open_repo(layout.root.as_std_path()) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("No git repository available for /api/hotspots: {}", e);
            return Ok(Vec::new());
        }
    };

    let storage = match StorageManager::open_read_only_sqlite_only(layout) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("Storage not available for /api/hotspots: {}", e);
            return Ok(Vec::new());
        }
    };

    let mut config = match load_ledger_config(layout) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Failed to load config for /api/hotspots: {}", e);
            Config::default()
        }
    };
    crate::impact::budget::apply_resolved_history_budget(&mut config, None);

    let history_provider = GixHistoryProvider::new(&repo);
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let query = HotspotQuery {
        limit: limit.unwrap_or(config.hotspots.limit),
        commits: config.hotspots.max_commits,
        days,
        decay_half_life: config.hotspots.decay_half_life,
        budget: Some(crate::impact::budget::AnalysisBudget::from_secs(
            config.hotspots.history_budget_secs,
            cancel,
        )),
        ..Default::default()
    };
    let calc =
        crate::impact::hotspots::calculate_hotspots_detailed(&storage, &history_provider, &query)
            .map_err(|e| miette!("Failed to calculate hotspots: {}", e))?;
    crate::impact::budget::warn_history_truncated(
        "/api/hotspots",
        calc.walk_stop,
        calc.commits_walked,
        query.commits,
    );
    Ok(calc.hotspots)
}

/// Fetch hotspots and map to `HotspotResponse` DTOs with git metadata
/// enrichment.
pub(crate) fn fetch_hotspots_response(
    layout: &Layout,
    limit: Option<usize>,
    days: Option<u64>,
    cache: &Mutex<GitMetaCacheEntry>,
) -> Result<Vec<HotspotResponse>> {
    let hotspots = fetch_hotspots(layout, limit, days)?;

    if hotspots.is_empty() {
        return Ok(Vec::new());
    }

    // TA30: Try reading git metadata from project_files first.
    let file_paths: Vec<String> = hotspots
        .iter()
        .map(|h| h.path.to_string_lossy().replace('\\', "/"))
        .collect();

    let mut git_meta: HashMap<String, (String, String)> = HashMap::new();
    let mut need_cache_fallback = false;

    if let Ok(storage) = StorageManager::open_read_only_sqlite_only(layout) {
        let conn = storage.get_connection();
        for chunk in file_paths.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let query = format!(
                "SELECT file_path, last_touched_at, last_contributor FROM project_files \
                 WHERE REPLACE(file_path, '\\', '/') IN ({}) \
                 AND last_touched_at IS NOT NULL",
                placeholders
            );
            match conn.prepare(&query) {
                Ok(mut stmt) => {
                    let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    });
                    if let Ok(rows) = rows {
                        for row in rows.flatten() {
                            let (path, ts, author) = row;
                            if let (Some(ts), Some(author)) = (ts, author) {
                                git_meta.insert(path, (ts, author));
                            }
                        }
                    }
                }
                Err(_) => {
                    // Column might not exist on old DBs — fall back to cache.
                    need_cache_fallback = true;
                }
            }
        }
    } else {
        need_cache_fallback = true;
    }

    // Check if we got metadata for all files from SQLite. If not, fall back
    // to the TTL cache (TA29 interim solution).
    let all_covered = file_paths.iter().all(|p| git_meta.contains_key(p));
    if !all_covered || need_cache_fallback {
        // Use the TTL cache for any files not covered by project_files.
        let mut cache_guard = cache.blocking_lock();
        let now = Instant::now();
        let needs_refresh = git_meta_cache_needs_refresh(&cache_guard, now);

        if needs_refresh {
            let new_map = build_git_metadata_map(&layout.root)?;
            *cache_guard = Some((now, new_map));
        }

        if let Some((_, ref cached_map)) = *cache_guard {
            for path in &file_paths {
                let normalized = path.replace('\\', "/");
                if !git_meta.contains_key(&normalized)
                    && let Some((ts, author)) = cached_map.get(&normalized)
                {
                    git_meta.insert(normalized.clone(), (ts.clone(), author.clone()));
                }
            }
        }
        drop(cache_guard);
    }

    Ok(map_hotspots_to_responses(&hotspots, &git_meta))
}

/// `GET /api/config` — daemon configuration (secrets redacted).
#[utoipa::path(
    get,
    path = "/api/config",
    operation_id = "getConfig",
    tag = "config",
    responses(
        (status = 200, description = "Daemon configuration", body = ConfigResponse)
    )
)]
pub(crate) async fn config_handler(
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, WebError> {
    let layout = state.layout.clone();
    let (config, telemetry) = tokio::task::spawn_blocking(move || {
        let config = load_ledger_config(&layout).unwrap_or_default();
        #[cfg(feature = "usage-metrics")]
        let enabled = crate::commands::usage::is_usage_enabled();
        #[cfg(not(feature = "usage-metrics"))]
        let enabled = false;
        (config, if enabled { "enabled" } else { "disabled" })
    })
    .await
    .map_err(|e| WebError::Internal(format!("Background task failed: {}", e)))?;

    // A machine choice moves the address to `generation_url`.
    let local_url = if config.local_model.base_url.is_empty() {
        config
            .local_model
            .generation_url
            .clone()
            .unwrap_or_default()
    } else {
        config.local_model.base_url.clone()
    };
    let llm_backend = if local_url.is_empty() {
        "none".to_string()
    } else {
        // 0614: origin only (no userinfo, path or query).
        format!(
            "local ({})",
            crate::local_model::egress::shown_origin(&local_url)
        )
    };

    Ok(Json(ConfigResponse {
        project: state.layout.get_project_id(),
        repo_path: state.layout.root.to_string(),
        ledger_path: state.layout.state_subdir().join("ledger.db").to_string(),
        graph_path: state.layout.state_subdir().join("ledger.cozo").to_string(),
        signing_key: "Ed25519 · configured".to_string(),
        llm_backend,
        polling_interval: "30s".to_string(),
        telemetry: telemetry.to_string(),
        version: format!("ledgerful {}", env!("CARGO_PKG_VERSION")),
    }))
}

/// Locked body for builds that do not embed the dashboard.
/// Release builds with `embed-spa` do not call the fallback handler, so this
/// const is unused there. It stays unconditional so every other build and the
/// unit test name one sentence.
#[cfg_attr(all(not(debug_assertions), feature = "embed-spa"), allow(dead_code))]
pub(crate) const EMBEDDED_SPA_FALLBACK_MESSAGE: &str = "No embedded dashboard in this build. Pass --spa-dir pointing at a ledgerful-frontend out/ directory, or install a GitHub release binary.";

/// Embedded SPA assets bundled at release time when `embed-spa` is on.
/// Debug builds and default release builds do not compile this derive:
/// the dev loop uses `--spa-dir`, and a source install has no sibling `out/`.
#[cfg(all(not(debug_assertions), feature = "embed-spa"))]
#[derive(rust_embed::RustEmbed)]
#[folder = "../ledgerful-frontend/out"]
#[exclude = "**/Banner.png"]
#[exclude = "**/Icon.png"]
struct SpaAssets;

/// Serve an exact static asset or its emitted directory index. Unknown paths
/// fall back to `index.html` so client-side routing works, except under
/// `/_next`, where a missing asset is a 404.
#[cfg(all(not(debug_assertions), feature = "embed-spa"))]
pub(crate) async fn embedded_spa_handler(uri: axum::http::Uri) -> Result<Response, WebError> {
    let request_path = uri.path();
    serve_embedded_asset(request_path)
}

/// Which embedded asset a dashboard request is served from.
#[cfg(any(test, all(not(debug_assertions), feature = "embed-spa")))]
#[derive(Debug, PartialEq, Eq)]
enum SpaResolution {
    /// Serve this asset key (relative to the export root).
    Serve(String),
    /// A `/_next` asset request with no exact match.
    NextMiss,
    /// No match and no `index.html` to fall back to.
    MissingIndex,
}

/// Resolve a request path to an embedded asset key: the exact asset, else its
/// emitted directory index, else `index.html` for client-side routing.
#[cfg(any(test, all(not(debug_assertions), feature = "embed-spa")))]
fn resolve_spa_key(request_path: &str, exists: impl Fn(&str) -> bool) -> SpaResolution {
    let asset_path = request_path.trim_start_matches('/');
    if exists(asset_path) {
        return SpaResolution::Serve(asset_path.to_string());
    }
    // `/_next` holds build assets only: a miss is a missing file, never a page.
    // Segment match, so `/_nextish` stays an ordinary route.
    if asset_path == "_next" || asset_path.starts_with("_next/") {
        return SpaResolution::NextMiss;
    }
    if !asset_path.is_empty() {
        let directory = asset_path.strip_suffix('/').unwrap_or(asset_path);
        let directory_index = format!("{directory}/index.html");
        if exists(&directory_index) {
            return SpaResolution::Serve(directory_index);
        }
    }
    if exists("index.html") {
        SpaResolution::Serve("index.html".to_string())
    } else {
        SpaResolution::MissingIndex
    }
}

/// `Cache-Control` for an embedded response, keyed on the served asset key.
#[cfg(any(test, all(not(debug_assertions), feature = "embed-spa")))]
fn spa_cache_control(served_key: &str) -> &'static str {
    // Only these export directories hold content-hashed file names. Everything
    // else (HTML, RSC `.txt` payloads, the fixed-build-id manifests under
    // `_next/static/<build-id>/`) keeps its URL across builds and must revalidate.
    const HASHED_PREFIXES: [&str; 2] = ["_next/static/chunks/", "_next/static/media/"];
    if HASHED_PREFIXES
        .iter()
        .any(|prefix| served_key.starts_with(prefix))
    {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

#[cfg(all(not(debug_assertions), feature = "embed-spa"))]
fn serve_embedded_asset(request_path: &str) -> Result<Response, WebError> {
    let missing_index = || WebError::Internal("index.html missing from embedded SPA".to_string());
    let key = match resolve_spa_key(request_path, |key| SpaAssets::get(key).is_some()) {
        SpaResolution::Serve(key) => key,
        SpaResolution::NextMiss => return Err(WebError::NotFound),
        SpaResolution::MissingIndex => return Err(missing_index()),
    };
    let file = SpaAssets::get(&key).ok_or_else(missing_index)?;

    let content_type = mime_guess::from_path(&key)
        .first_or_octet_stream()
        .to_string();

    let mut response = Response::new(axum::body::Body::from(file.data.into_owned()));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(spa_cache_control(&key)),
    );

    Ok(response)
}

/// Fallback when this build does not embed the dashboard. `--spa-dir` is chosen
/// in the router before this handler runs.
#[cfg(not(all(not(debug_assertions), feature = "embed-spa")))]
pub(crate) async fn embedded_spa_handler(_uri: axum::http::Uri) -> Result<Response, WebError> {
    Ok((StatusCode::NOT_FOUND, EMBEDDED_SPA_FALLBACK_MESSAGE).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;
    use std::process::Command;
    use tempfile::tempdir;

    fn init_git_repo_with_commit(root: &std::path::Path) {
        let run = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(root)
                    .status()
                    .unwrap()
                    .success(),
                "git {} failed",
                args.join(" ")
            );
        };
        run(&["init", "--quiet"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test User"]);
        std::fs::write(root.join("marker.txt"), "hello\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "--quiet", "-m", "initial commit"]);
    }

    #[test]
    fn change_response_uses_camel_case_keys() {
        let response = ChangeResponse {
            id: "abc123".to_string(),
            path: "src/main.rs".to_string(),
            status: "Committed".to_string(),
            summary: "init".to_string(),
            author: "dev".to_string(),
            time_ago: "just now".to_string(),
            file_count: 1,
            additions: 2,
            deletions: 3,
            risk: "LOW".to_string(),
        };
        let value = serde_json::to_value(response).unwrap();
        assert_eq!(value["timeAgo"].as_str(), Some("just now"));
        assert_eq!(value["fileCount"].as_u64(), Some(1));
        assert_eq!(value["additions"].as_u64(), Some(2));
        assert_eq!(value["deletions"].as_u64(), Some(3));
        assert!(value.get("time_ago").is_none());
    }

    #[test]
    fn embedded_spa_fallback_message_is_the_locked_sentence() {
        assert_eq!(
            EMBEDDED_SPA_FALLBACK_MESSAGE,
            "No embedded dashboard in this build. Pass --spa-dir pointing at a ledgerful-frontend out/ directory, or install a GitHub release binary."
        );
    }

    /// Export-shaped fixture tree for the embedded-serving helpers.
    fn spa_fixture() -> tempfile::TempDir {
        let tmp = tempdir().unwrap();
        for key in [
            "index.html",
            "changes/index.html",
            "changes.html",
            "favicon.ico",
            "__next._tree.txt",
            "404.html",
            "_next/static/index.html",
            "_next/static/chunks/abc123.js",
            "_next/static/media/font.woff2",
            "_next/static/ledgerful-frontend/_buildManifest.js",
        ] {
            let path = tmp.path().join(key);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, key).unwrap();
        }
        tmp
    }

    fn served_key(root: &std::path::Path, request_path: &str) -> SpaResolution {
        resolve_spa_key(request_path, |key| root.join(key).is_file())
    }

    #[test]
    fn spa_cache_control_html_revalidates_hashed_assets_immutable() {
        let tmp = spa_fixture();
        for request_path in [
            "/",
            "/__unknown__/",
            "/changes",
            "/changes/",
            "/changes.html",
            "/favicon.ico",
            "/__next._tree.txt",
            "/404.html",
            "/_next/static/ledgerful-frontend/_buildManifest.js",
        ] {
            let SpaResolution::Serve(key) = served_key(tmp.path(), request_path) else {
                panic!("{request_path} must resolve to an asset");
            };
            assert_eq!(
                spa_cache_control(&key),
                "no-cache",
                "{request_path} (served key {key}) must revalidate"
            );
        }
        for key in [
            "_next/static/chunks/abc123.js",
            "_next/static/media/font.woff2",
        ] {
            assert_eq!(
                served_key(tmp.path(), &format!("/{key}")),
                SpaResolution::Serve(key.to_string())
            );
            assert_eq!(
                spa_cache_control(key),
                "public, max-age=31536000, immutable",
                "{key} is content-hashed"
            );
        }
    }

    #[test]
    fn spa_request_next_miss_is_not_found_pages_still_fall_back() {
        let tmp = spa_fixture();
        for request_path in [
            "/_next/static/chunks/missing.js",
            "/_next/static/",
            "/_next",
            "/_next/",
        ] {
            assert_eq!(
                served_key(tmp.path(), request_path),
                SpaResolution::NextMiss,
                "{request_path} must not fall back to a page"
            );
        }
        for (request_path, key) in [
            (
                "/_next/static/chunks/abc123.js",
                "_next/static/chunks/abc123.js",
            ),
            ("/_nextish", "index.html"),
            ("/__unknown__/", "index.html"),
            ("/changes", "changes/index.html"),
            ("/changes/", "changes/index.html"),
            ("/", "index.html"),
        ] {
            assert_eq!(
                served_key(tmp.path(), request_path),
                SpaResolution::Serve(key.to_string()),
                "{request_path}"
            );
        }
        let empty = tempdir().unwrap();
        assert_eq!(
            served_key(empty.path(), "/changes"),
            SpaResolution::MissingIndex
        );
    }

    #[cfg(not(all(not(debug_assertions), feature = "embed-spa")))]
    #[tokio::test]
    async fn embedded_spa_fallback_handler_returns_not_found_with_locked_sentence() {
        let response = embedded_spa_handler(axum::http::Uri::from_static("/"))
            .await
            .expect("fallback handler returns Ok");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .expect("fallback body");
        assert_eq!(bytes.as_ref(), EMBEDDED_SPA_FALLBACK_MESSAGE.as_bytes());
    }

    #[cfg(all(not(debug_assertions), feature = "embed-spa"))]
    #[test]
    fn embedded_bundle_excludes_unused_marketing_assets() {
        assert!(SpaAssets::get("Banner.png").is_none());
        assert!(SpaAssets::get("Icon.png").is_none());
        assert!(SpaAssets::get("public/Banner.png").is_none());
        assert!(SpaAssets::get("public/Icon.png").is_none());
    }

    #[cfg(all(not(debug_assertions), feature = "embed-spa"))]
    #[test]
    fn embedded_bundle_includes_dashboard_assets() {
        assert!(
            SpaAssets::get("index.html").is_some(),
            "index.html must be present in the embedded SPA bundle"
        );
        let has_dashboard_route = SpaAssets::iter().any(|f| {
            f.starts_with("dashboard")
                || f.starts_with("ledger")
                || f.starts_with("changes")
                || f.starts_with("hotspots")
                || f.starts_with("settings")
        });
        assert!(
            has_dashboard_route,
            "Expected dashboard route files in embedded bundle (e.g. dashboard.html, ledger.html)"
        );
    }

    #[cfg(all(not(debug_assertions), feature = "embed-spa"))]
    #[rstest::rstest]
    #[case("/", "index.html")]
    #[case("/changes", "changes/index.html")]
    #[case("/changes/", "changes/index.html")]
    #[case("/changes/index.html", "changes/index.html")]
    #[case("/changes.html", "changes.html")]
    #[case("/__unknown_dashboard_route__/", "index.html")]
    #[tokio::test]
    async fn embedded_spa_handler_serves_expected_exported_html(
        #[case] request_path: &'static str,
        #[case] asset_path: &str,
    ) {
        let expected = SpaAssets::get(asset_path).expect("expected dashboard export asset");
        let response = embedded_spa_handler(axum::http::Uri::from_static(request_path))
            .await
            .expect("embedded handler returns Ok");
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html");
        let body = axum::body::to_bytes(response.into_body(), expected.data.len())
            .await
            .expect("expected document bytes");
        assert_eq!(body.as_ref(), expected.data.as_ref());
    }

    /// SHA-256 CSP tokens (`sha256-<base64>`) of every inline `<script>` in `html`.
    #[cfg(all(not(debug_assertions), feature = "embed-spa"))]
    fn inline_script_hashes(html: &str) -> Vec<String> {
        use base64::Engine;
        use sha2::{Digest, Sha256};
        let mut hashes = Vec::new();
        let mut rest = html;
        while let Some(start) = rest.find("<script") {
            let after = &rest[start..];
            let open_end = after.find('>').expect("script open tag ends");
            let open_tag = &after[..open_end];
            let body_and_rest = &after[open_end + 1..];
            let close = body_and_rest.find("</script>").expect("script close tag");
            if !open_tag.contains(" src=") {
                let digest = Sha256::digest(&body_and_rest.as_bytes()[..close]);
                hashes.push(format!(
                    "sha256-{}",
                    base64::engine::general_purpose::STANDARD.encode(digest)
                ));
            }
            rest = &body_and_rest[close + "</script>".len()..];
        }
        hashes
    }

    #[cfg(all(not(debug_assertions), feature = "embed-spa"))]
    #[tokio::test]
    async fn embedded_spa_handler_real_bundle_cache_and_next_miss() {
        async fn get(path: &str) -> Result<Response, WebError> {
            embedded_spa_handler(path.parse::<axum::http::Uri>().expect("uri")).await
        }
        async fn body_text(response: Response) -> String {
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024)
                .await
                .expect("body");
            String::from_utf8(bytes.to_vec()).expect("utf-8 body")
        }
        const IMMUTABLE: &str = "public, max-age=31536000, immutable";

        // Pages revalidate, and every inline script they carry is allowed by the
        // vendored CSP the embedded server sends.
        let csp = crate::commands::web::server::csp::embedded_csp();
        let mut page_chunk = None;
        for page in ["/", "/changes/"] {
            let response = get(page).await.expect("page served");
            assert_eq!(response.status(), axum::http::StatusCode::OK, "{page}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "no-cache",
                "{page}"
            );
            let html = body_text(response).await;
            let hashes = inline_script_hashes(&html);
            assert!(!hashes.is_empty(), "{page} has inline scripts");
            for hash in hashes {
                assert!(
                    csp.contains(&format!("'{hash}'")),
                    "{page} inline script {hash} is not in the embedded CSP"
                );
            }
            if page_chunk.is_none() {
                page_chunk = html
                    .split("\"/_next/static/chunks/")
                    .skip(1)
                    .filter_map(|tail| tail.split('"').next())
                    .find(|name| name.ends_with(".js"))
                    .map(|name| format!("/_next/static/chunks/{name}"));
            }
        }

        // A chunk referenced by the home page is served as immutable JavaScript.
        let chunk = page_chunk.expect("home page references a _next/static/chunks/*.js file");
        let response = get(&chunk).await.expect("referenced chunk served");
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            IMMUTABLE,
            "{chunk}"
        );
        let mime = response.headers()[header::CONTENT_TYPE]
            .to_str()
            .expect("ascii mime");
        assert!(mime.contains("javascript"), "{chunk} served as {mime}");

        // Every bundled media file is immutable; the fixed-build-id manifests are not.
        let keys: Vec<String> = SpaAssets::iter().map(|k| k.into_owned()).collect();
        for key in keys.iter().filter(|k| k.starts_with("_next/static/media/")) {
            let response = get(&format!("/{key}")).await.expect("media served");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                IMMUTABLE,
                "{key}"
            );
        }
        let manifest = keys
            .iter()
            .find(|k| k.starts_with("_next/static/") && k.ends_with("/_buildManifest.js"))
            .expect("bundle has a _buildManifest.js");
        assert!(
            !manifest.starts_with("_next/static/chunks/")
                && !manifest.starts_with("_next/static/media/")
        );
        let response = get(&format!("/{manifest}")).await.expect("manifest served");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "no-cache",
            "{manifest}"
        );

        // A missing `/_next` asset is a problem+json 404, never the dashboard page.
        for missing in ["/_next/static/chunks/__missing__.js", "/_next/static/"] {
            let error = get(missing).await.expect_err("missing _next asset");
            assert!(matches!(error, WebError::NotFound), "{missing}: {error:?}");
            let response = error.into_response();
            assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/problem+json",
                "{missing}"
            );
        }
    }

    #[test]
    fn snapshot_returns_typed_dto_collections() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        init_git_repo_with_commit(layout.root.as_std_path());

        let cache = Mutex::new(None);
        let snapshot = compute_snapshot(&layout, &cache).unwrap();

        assert!(
            !snapshot.recent_changes.is_empty(),
            "recent_changes should have at least one entry"
        );
        for change in &snapshot.recent_changes {
            assert!(!change.id.is_empty(), "ChangeResponse.id must be populated");
            assert!(!change.path.is_empty());
            assert!(!change.status.is_empty());
        }

        for hotspot in &snapshot.top_hotspots {
            assert!(
                !hotspot.id.is_empty(),
                "HotspotResponse.id must be populated"
            );
            assert!(!hotspot.file_path.is_empty());
            assert!(hotspot.rank >= 1, "HotspotResponse.rank must be 1-based");
        }
    }

    #[test]
    fn snapshot_serializes_typed_arrays() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        init_git_repo_with_commit(layout.root.as_std_path());

        let cache = Mutex::new(None);
        let snapshot = compute_snapshot(&layout, &cache).unwrap();
        let value = serde_json::to_value(&snapshot).unwrap();

        let recent = value["recent_changes"].as_array().unwrap();
        if !recent.is_empty() {
            let first = &recent[0];
            assert!(
                first.get("timeAgo").is_some(),
                "camelCase timeAgo must be present"
            );
            assert!(
                first.get("fileCount").is_some(),
                "camelCase fileCount must be present"
            );
            assert!(first.get("id").is_some(), "id must be present");
            assert!(first.get("time_ago").is_none(), "snake_case must not leak");
        }

        let hotspots = value["top_hotspots"].as_array().unwrap();
        for h in hotspots {
            assert!(
                h.get("filePath").is_some(),
                "camelCase filePath must be present"
            );
            assert!(
                h.get("riskLevel").is_some(),
                "camelCase riskLevel must be present"
            );
            assert!(h.get("rank").is_some(), "rank must be present");
        }
    }

    #[test]
    fn empty_snapshot_has_typed_empty_arrays() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);

        let snapshot = empty_snapshot(&layout);
        assert!(snapshot.recent_changes.is_empty());
        assert!(snapshot.top_hotspots.is_empty());

        let value = serde_json::to_value(&snapshot).unwrap();
        assert!(value["recent_changes"].is_array());
        assert!(value["top_hotspots"].is_array());
    }

    #[test]
    fn sync_status_response_serializes_snake_case() {
        let response = SyncStatusResponse {
            device_id: Some("device-123".to_string()),
            last_extract_at: Some("2026-06-30T12:00:00Z".to_string()),
            last_apply_at: None,
            last_run_at: None,
        };
        let value = serde_json::to_value(response).unwrap();
        assert!(
            value.get("device_id").is_some(),
            "snake_case device_id must be present"
        );
        assert!(value.get("last_extract_at").is_some());
        assert!(value.get("last_apply_at").is_some());
        assert!(value.get("last_run_at").is_some());
        assert!(value.get("deviceId").is_none(), "camelCase must not leak");
    }

    #[test]
    fn web_error_not_implemented_returns_501() {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;

        let err = WebError::NotImplemented("test".to_string());
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    }
}

#[cfg(test)]
mod discovery_contract_tests {
    use super::*;
    #[test]
    #[serial_test::serial(env)]
    fn safe_display_names_and_additive_wire_shape() {
        assert_eq!(safe_discovery_label(Some("Repo 1._-")), "Repo 1._-");
        for name in [
            "",
            "...",
            " leading",
            "trailing ",
            "caf\u{e9}",
            "a/b",
            &"a".repeat(65),
        ] {
            assert_eq!(safe_discovery_label(Some(name)), "Local repository");
        }
        let capability = ChangeEvidenceCapability {
            schema_version: 1,
            status: "disabled".into(),
            reason_code: None,
            repo_scope: None,
            display_name: None,
        };
        assert_eq!(
            serde_json::to_value(capability).unwrap(),
            serde_json::json!({"schemaVersion": 1, "status": "disabled"})
        );
        let change = ChangeResponse {
            id: "working-tree".into(),
            path: "x".into(),
            status: "Uncommitted".into(),
            summary: "x".into(),
            author: "x".into(),
            time_ago: "now".into(),
            file_count: 1,
            additions: 0,
            deletions: 0,
            risk: "LOW".into(),
        };
        let legacy = serde_json::to_value(&change).unwrap();
        let list = serde_json::to_value(ChangesListResponse {
            change,
            evidence_key: None,
        })
        .unwrap();
        assert_eq!(legacy, list);
    }
}

#[cfg(test)]
mod unset_model_tests {
    use super::model_reachable;

    #[test]
    fn an_unset_model_is_not_reachable() {
        assert!(!model_reachable(None));
        assert!(!model_reachable(Some("")));
    }
}

/// 0614 PR-1 (D2): the web status probe under `LEDGERFUL_NO_NETWORK`.
#[cfg(test)]
mod no_network_d2_tests {
    use super::model_reachable;
    use crate::test_support::conn_probe::ConnProbe;
    use crate::util::network::NO_NETWORK_ENV;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    /// DoD-5 (CONTROL): `/status` model probe reports false with zero connections.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_web_model_reachable_zero_connections() {
        let probe = ConnProbe::serve_model();
        let _flag = TempEnv::set(NO_NETWORK_ENV, "1");
        assert!(!model_reachable(Some(&probe.url())));
        assert_eq!(probe.accepts(), 0);
    }
}

/// 0614 PR-3 (D1): the web status probe is origin-authorized before any socket.
#[cfg(test)]
mod origin_d1_tests {
    use super::{answers_status, model_reachable};
    use crate::commands::web::types::{AnswersState, AnswersStatus};
    use crate::test_support::conn_probe::ConnProbe;
    use crate::test_support::provider_origins::TestProviderOrigins;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    fn other_origin_status(allowlisted: bool) -> (bool, usize) {
        let probe = ConnProbe::serve_model();
        let _origins = TestProviderOrigins::new().with_test_resolver("model.test");
        let _flag = TempEnv::remove(crate::util::network::NO_NETWORK_ENV);
        let url = format!("http://model.test:{}", probe.port());
        let _allow = if allowlisted {
            TempEnv::set("LEDGERFUL_MODEL_ALLOWED_ORIGINS", &url)
        } else {
            TempEnv::remove("LEDGERFUL_MODEL_ALLOWED_ORIGINS")
        };
        let reachable = model_reachable(Some(&url));
        (reachable, probe.accepts())
    }

    /// 0774: the status says what answers, and does not call "nothing set up"
    /// or "switched off" unreachable.
    #[test]
    #[serial_test::serial(env)]
    fn status_says_what_answers() {
        use crate::config::machine::AnswersMode;
        use crate::config::model::{Config, Provider, ProviderEntry};
        use crate::local_model::egress::override_answers;

        let _key = TempEnv::remove("OPENROUTER_API_KEY");
        let none = |_: &str| None;
        let mut config = Config::default();
        let state = |config: &Config, mode| {
            let _mode = override_answers(mode);
            answers_status(config, &none, &none)
        };
        let expected = |state, name: Option<&str>, key_missing| AnswersStatus {
            state,
            name: name.map(str::to_string),
            key_missing,
        };

        assert_eq!(
            state(&config, AnswersMode::Off),
            expected(AnswersState::Off, None, false)
        );
        assert_eq!(
            state(&config, AnswersMode::Local),
            expected(AnswersState::NotSet, None, false)
        );
        let cloud = AnswersMode::Cloud {
            provider: Provider::OpenRouter,
            model: None,
        };
        assert_eq!(
            state(&config, cloud),
            expected(AnswersState::Cloud, Some("OpenRouter"), true)
        );
        config.local_model.base_url = "http://127.0.0.1:9".to_string();
        assert_eq!(
            state(&config, AnswersMode::Local),
            expected(AnswersState::Local, None, false)
        );

        config.ask.providers.priority = [Provider::Local, Provider::Gemini]
            .map(|backend| ProviderEntry {
                backend,
                model: None,
                timeout_secs: None,
                api_key_env: None,
                base_url: None,
            })
            .to_vec();
        // With a local model, a project's list does not send to the cloud (0747).
        assert_eq!(
            answers_status(&config, &none, &none),
            expected(AnswersState::Listed, Some("Local"), false)
        );
        config.local_model.base_url.clear();
        assert_eq!(
            answers_status(&config, &none, &none),
            expected(
                AnswersState::Listed,
                Some("Local, not set up; Gemini"),
                false
            )
        );
    }

    /// DoD-20 (RED): a repository-config URL on an unlisted origin is never probed.
    #[test]
    #[serial_test::serial(env)]
    fn unauthorized_origin_zero_connections_web_status() {
        let (reachable, accepts) = other_origin_status(false);
        assert_eq!(accepts, 0, "unauthorized origin probed by /status");
        assert!(
            !reachable,
            "an unauthorized origin must not report reachable"
        );
    }

    /// DoD-20 (CONTROL): the same origin, allowlisted by the host, is probed.
    #[test]
    #[serial_test::serial(env)]
    fn authorized_origin_reaches_listener_web_status() {
        let (reachable, accepts) = other_origin_status(true);
        assert!(accepts >= 1, "allowlisted origin not probed");
        assert!(reachable);
    }
}
