//! Authenticated Server-Sent Events endpoint (`GET /api/events`).
//!
//! Streams narrow [`DaemonEvent`] snapshots on connect and whenever the
//! change detector observes a ledger `PRAGMA data_version` bump. Terminates
//! cleanly when [`AppState::shutdown`] is set so graceful shutdown does not
//! hang on open streams (track 0085 / DoD-6).

use crate::commands::web::server::startup::open_ledger_connection;
use crate::commands::web::state::AppState;
use crate::commands::web::types::DaemonEvent;
use crate::ledger::db::LedgerDb;
use crate::state::layout::Layout;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::stream::{Stream, unfold};
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

/// Detector poll interval (DoD-3 ≤5 s budget; DoD-5 idle cost is one pragma).
pub const DETECTOR_TICK: Duration = Duration::from_millis(500);

/// SSE comment keep-alive interval (local dashboard; low chatter).
pub const SSE_KEEPALIVE: Duration = Duration::from_secs(15);

/// Stable SSE `event:` name for daemon status payloads.
pub const DAEMON_EVENT_NAME: &str = "daemon";

/// Build a [`DaemonEvent`] from layout (drift counts + readiness files).
///
/// Mirrors the readiness bits of `handlers::compute_status` but **never**
/// probes model reachability or `is_demo`.
pub(crate) fn build_daemon_event(layout: &Layout) -> DaemonEvent {
    let counts = drift_counts(layout);
    let (pending_transactions, unaudited_drift) = counts.unwrap_or((0, 0));
    let index_ready = layout
        .search_index_dir()
        .read_dir()
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    let graph_ready = layout.state_subdir().join("ledger.cozo").exists();
    DaemonEvent {
        pending_transactions,
        unaudited_drift,
        counts_known: counts.is_some(),
        index_ready,
        graph_ready,
    }
}

/// Drift counts, or `None` when they are genuinely unknown.
///
/// A missing `ledger.db` means there is nothing to count, so `Some((0, 0))` is a
/// real answer. A database that exists but cannot be opened or counted is not a
/// clean result, and must not be reported as zeros.
fn drift_counts(layout: &Layout) -> Option<(usize, usize)> {
    let db_path = layout.state_subdir().join("ledger.db");
    match db_path.try_exists() {
        // Nothing to count yet: zeros are a real answer.
        Ok(false) => return Some((0, 0)),
        Ok(true) => {}
        // A stat failure (permissions on the state dir, I/O) is not "missing".
        Err(error) => {
            tracing::debug!("build_daemon_event: ledger stat failed: {error}");
            return None;
        }
    }
    match open_ledger_connection(db_path.as_std_path()) {
        Ok(conn) => {
            let db = LedgerDb::new(&conn);
            match db.drift_status_counts() {
                Ok(counts) => Some(counts),
                Err(error) => {
                    tracing::debug!("build_daemon_event: ledger count failed: {error}");
                    None
                }
            }
        }
        Err(error) => {
            tracing::debug!("build_daemon_event: ledger open failed: {error}");
            None
        }
    }
}

fn event_to_sse(event: &DaemonEvent) -> Event {
    let data = serde_json::to_string(event).unwrap_or_else(|_| {
        // Extremely unlikely for this flat struct; empty object keeps the frame valid.
        "{}".to_string()
    });
    Event::default().event(DAEMON_EVENT_NAME).data(data)
}

/// `GET /api/events` — authenticated SSE stream of [`DaemonEvent`].
///
/// Wire format:
/// - `event: daemon`
/// - `data: <json DaemonEvent camelCase>`
/// - Keep-alive comments every [`SSE_KEEPALIVE`]
///
/// Auth: inherits `token_layer` (Bearer). Missing/invalid token → 403 before
/// the stream opens.
#[utoipa::path(
    get,
    path = "/api/events",
    operation_id = "getEvents",
    tag = "events",
    responses(
        (
            status = 200,
            description = "SSE stream of DaemonEvent frames (event name `daemon`)",
            content_type = "text/event-stream",
            body = DaemonEvent
        ),
        (status = 403, description = "Missing or invalid Bearer token")
    )
)]
pub async fn events_handler(
    State(state): State<Arc<AppState>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let layout = state.layout.clone();
    let rx = state.subscribe_events();
    let shutdown_rx = state.shutdown_rx();

    let stream = unfold(
        StreamPhase::Snapshot {
            layout,
            rx,
            shutdown_rx,
        },
        |phase| async move {
            match phase {
                StreamPhase::Snapshot {
                    layout,
                    rx,
                    shutdown_rx,
                } => {
                    if *shutdown_rx.borrow() {
                        return None;
                    }
                    let snap = build_daemon_event(&layout);
                    let frame = event_to_sse(&snap);
                    Some((
                        Ok(frame),
                        StreamPhase::Live {
                            layout,
                            rx,
                            shutdown_rx,
                        },
                    ))
                }
                StreamPhase::Live {
                    layout,
                    mut rx,
                    mut shutdown_rx,
                } => loop {
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            // Sender dropped or flag set → end stream.
                            if changed.is_err() || *shutdown_rx.borrow() {
                                return None;
                            }
                        }
                        msg = rx.recv() => {
                            match msg {
                                Ok(event) => {
                                    let frame = event_to_sse(&event);
                                    return Some((
                                        Ok(frame),
                                        StreamPhase::Live {
                                            layout,
                                            rx,
                                            shutdown_rx,
                                        },
                                    ));
                                }
                                Err(RecvError::Lagged(_)) => {
                                    // Slow consumer: resync with a fresh snapshot; never kill stream.
                                    let snap = build_daemon_event(&layout);
                                    let frame = event_to_sse(&snap);
                                    return Some((
                                        Ok(frame),
                                        StreamPhase::Live {
                                            layout,
                                            rx,
                                            shutdown_rx,
                                        },
                                    ));
                                }
                                Err(RecvError::Closed) => return None,
                            }
                        }
                    }
                },
            }
        },
    );

    Sse::new(stream).keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE).text("keepalive"))
}

enum StreamPhase {
    Snapshot {
        layout: Layout,
        rx: broadcast::Receiver<DaemonEvent>,
        shutdown_rx: watch::Receiver<bool>,
    },
    Live {
        layout: Layout,
        rx: broadcast::Receiver<DaemonEvent>,
        shutdown_rx: watch::Receiver<bool>,
    },
}

/// Spawn the ledger change detector. Cancels when `shutdown_rx` becomes true.
///
/// Holds one SQLite connection open and issues `PRAGMA data_version` in
/// **autocommit** each tick (no open transaction — WAL isolation trap).
pub fn spawn_change_detector(
    layout: Layout,
    event_tx: broadcast::Sender<DaemonEvent>,
    shutdown_rx: watch::Receiver<bool>,
    tick: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let db_path = layout.state_subdir().join("ledger.db");
        let conn = open_owner_connection(db_path.as_std_path());
        run_change_detector(conn, layout, event_tx, shutdown_rx, tick).await;
    })
}

/// [`spawn_change_detector`] with the connection already opened by
/// [`open_owner_connection`].
pub(crate) fn spawn_change_detector_with(
    conn: Option<rusqlite::Connection>,
    layout: Layout,
    event_tx: broadcast::Sender<DaemonEvent>,
    shutdown_rx: watch::Receiver<bool>,
    tick: Duration,
) -> JoinHandle<()> {
    tokio::spawn(run_change_detector(
        conn,
        layout,
        event_tx,
        shutdown_rx,
        tick,
    ))
}

async fn run_change_detector(
    mut conn: Option<rusqlite::Connection>,
    layout: Layout,
    event_tx: broadcast::Sender<DaemonEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
    tick: Duration,
) {
    let db_path = layout.state_subdir().join("ledger.db");
    let mut last_version: Option<i64> = None;
    // Publish on the *next* successful baseline only after a failed/unavailable
    // read (DB missing then created). Cold-start with an existing DB stays silent
    // on first successful pragma so a client that connects immediately does not
    // get a spurious second `data:` with no mutation (DoD-5 idle).
    let mut publish_on_next_baseline = conn.is_none();

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    tracing::debug!("change detector shutting down");
                    break;
                }
            }
            _ = tokio::time::sleep(tick) => {
                if *shutdown_rx.borrow() {
                    break;
                }
                match read_data_version(&mut conn, db_path.as_std_path()) {
                    Ok(version) => {
                        match last_version {
                            None => {
                                last_version = Some(version);
                                if publish_on_next_baseline {
                                    publish_on_next_baseline = false;
                                    let event = build_daemon_event(&layout);
                                    let _ = event_tx.send(event);
                                }
                                // else: silent cold-start baseline (existing DB).
                            }
                            Some(prev) if prev == version => {
                                // Unchanged — no ledger reads, no send (DoD-5 idle).
                            }
                            Some(_) => {
                                last_version = Some(version);
                                let event = build_daemon_event(&layout);
                                // Lagged/no subscribers is fine.
                                let _ = event_tx.send(event);
                            }
                        }
                    }
                    Err(e) => {
                        tracing::debug!(
                            "change detector: data_version read failed (will retry): {e}"
                        );
                        // Drop and reopen next tick (missing/locked ledger.db).
                        // Next successful open must publish (DB appeared / recovered).
                        conn = None;
                        last_version = None;
                        publish_on_next_baseline = true;
                    }
                }
            }
        }
    }
}

/// Open the detector's connection and read the schema once, which makes SQLite
/// open the WAL and hold its shared memory. `None` when there is no database or
/// it cannot be read now; the detector then opens it on a later tick.
pub(crate) fn open_owner_connection(path: &Path) -> Option<rusqlite::Connection> {
    let conn = open_pragma_connection(path)?;
    match conn.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => Some(conn),
        Err(e) => {
            tracing::debug!("change detector: schema read failed: {e}");
            None
        }
    }
}

fn open_pragma_connection(path: &Path) -> Option<rusqlite::Connection> {
    if !path.exists() {
        return None;
    }
    match open_ledger_connection(path) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::debug!("change detector: open ledger failed: {e}");
            None
        }
    }
}

/// Read `PRAGMA data_version` as `i64` in autocommit (no transaction open).
fn read_data_version(conn: &mut Option<rusqlite::Connection>, path: &Path) -> Result<i64, String> {
    if conn.is_none() {
        *conn = open_pragma_connection(path);
    }
    let Some(c) = conn.as_ref() else {
        return Err("ledger.db not available".to_string());
    };
    c.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::tempdir;

    /// Phase 0 / §2.6: held-open read txn freezes data_version in WAL mode;
    /// autocommit sees commits from another connection.
    #[test]
    fn data_version_wal_isolation_trap() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("trap.db");

        let c1 = Connection::open(&path).unwrap();
        c1.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t(x INTEGER);")
            .unwrap();

        // --- Under an open read transaction, other commits are invisible ---
        c1.execute_batch("BEGIN").unwrap();
        let under_txn: i64 = c1
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();

        let c2 = Connection::open(&path).unwrap();
        c2.execute("INSERT INTO t VALUES (1)", []).unwrap();

        let still_under_txn: i64 = c1
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            under_txn, still_under_txn,
            "PRAGMA data_version must NOT move under a held-open read txn when another connection commits"
        );

        c1.execute_batch("COMMIT").unwrap();
        let after_commit: i64 = c1
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        assert_ne!(
            under_txn, after_commit,
            "after ending the read txn, data_version should observe the foreign commit"
        );

        // --- Pure autocommit path sees foreign commits ---
        let c3 = Connection::open(&path).unwrap();
        let auto_before: i64 = c3
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        c2.execute("INSERT INTO t VALUES (2)", []).unwrap();
        let auto_after: i64 = c3
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        assert_ne!(
            auto_before, auto_after,
            "autocommit PRAGMA data_version must move when another process commits"
        );
    }

    #[test]
    fn owner_connection_needs_a_readable_database() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        assert!(open_owner_connection(&path).is_none());
        assert!(!path.exists(), "a missing database is not created");

        std::fs::write(&path, [b'x'; 4096]).unwrap();
        assert!(open_owner_connection(&path).is_none());
    }

    #[test]
    fn build_daemon_event_missing_ledger_is_zero() {
        let dir = tempdir().unwrap();
        let layout = Layout::new(camino::Utf8Path::from_path(dir.path()).unwrap());
        let event = build_daemon_event(&layout);
        assert_eq!(event.pending_transactions, 0);
        assert_eq!(event.unaudited_drift, 0);
        assert!(
            event.counts_known,
            "a missing ledger is a real zero, not an unknown"
        );
        assert!(!event.index_ready);
        assert!(!event.graph_ready);
    }

    #[test]
    fn build_daemon_event_count_failure_is_unknown_not_zero() {
        let dir = tempdir().unwrap();
        let layout = Layout::new(camino::Utf8Path::from_path(dir.path()).unwrap());
        std::fs::create_dir_all(layout.state_subdir()).unwrap();
        // A real SQLite file with no schema: it opens, so the open path succeeds,
        // but the drift count query fails on the missing tables.
        rusqlite::Connection::open(layout.state_subdir().join("ledger.db")).unwrap();

        let event = build_daemon_event(&layout);

        assert!(
            !event.counts_known,
            "a failing count query must not be reported as a known zero"
        );
        assert_eq!(event.pending_transactions, 0);
        assert_eq!(event.unaudited_drift, 0);
    }

    #[test]
    fn build_daemon_event_unreadable_ledger_is_unknown_not_zero() {
        let dir = tempdir().unwrap();
        let layout = Layout::new(camino::Utf8Path::from_path(dir.path()).unwrap());
        // `ledger.db` exists but cannot be opened as a database, so the counts
        // are unknown. Reporting (0, 0) here would read as "clean".
        std::fs::create_dir_all(layout.state_subdir()).unwrap();
        std::fs::create_dir(layout.state_subdir().join("ledger.db")).unwrap();

        let event = build_daemon_event(&layout);

        assert!(
            !event.counts_known,
            "an unopenable ledger must be distinguishable from a clean result"
        );
        assert_eq!(event.pending_transactions, 0);
        assert_eq!(event.unaudited_drift, 0);
    }

    #[test]
    fn daemon_event_serializes_camel_case() {
        let event = DaemonEvent {
            pending_transactions: 2,
            unaudited_drift: 1,
            counts_known: true,
            index_ready: true,
            graph_ready: false,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("pendingTransactions"));
        assert!(json.contains("unauditedDrift"));
        assert!(json.contains("indexReady"));
        assert!(json.contains("graphReady"));
        assert!(json.contains("countsKnown"));
        assert!(!json.contains("model"));
        assert!(!json.contains("isDemo"));
        assert!(!json.contains("is_demo"));
    }
}
