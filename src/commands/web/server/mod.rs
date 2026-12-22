//! Web dashboard axum router and server submodules.

mod change_evidence;
pub mod csp;
pub mod git;
pub mod handlers;
pub mod health;
pub mod middleware;
pub mod router;
pub mod sse;
pub mod startup;

pub(crate) use change_evidence::__path_get_change_evidence;
#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) use change_evidence::read_response_for_test;

pub use handlers::{
    __path_changes_handler, __path_config_handler, __path_health_handler, __path_hotspots_handler,
    __path_ledger_handler, __path_ledger_search_handler, __path_ledger_tx_handler,
    __path_projects_handler, __path_session_exchange_handler, __path_session_handler,
    __path_snapshot_handler, __path_status_handler, __path_sync_status_handler,
};
pub use router::router;
pub use sse::{__path_events_handler, spawn_change_detector};
pub use startup::{make_connect_info_service, serve, serve_listener, serve_with_shutdown};
