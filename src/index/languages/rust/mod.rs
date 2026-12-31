use crate::index::observability::{ErrorHandlingPattern, LoggingPattern, TelemetryPattern};
use miette::Result;

mod attribute_uses;
mod call_facts;
pub mod calls;
pub mod common;
mod macro_calls;
pub mod models;
pub mod observability;
pub(crate) mod reexports;
mod route_mounts;
pub mod routes;
pub mod symbols;
mod test_twins;
pub(crate) mod use_places;

pub use calls::extract_calls;
pub use models::extract_data_models;
pub(crate) use route_mounts::join as join_mount_prefix;
pub use routes::{extract_file_routes, extract_routes};
pub use symbols::extract_symbols;

pub fn extract_logging_patterns(content: &str) -> Result<Vec<LoggingPattern>> {
    Ok(observability::extract_observability(content)?.logging)
}

pub fn extract_error_handling(content: &str) -> Result<Vec<ErrorHandlingPattern>> {
    Ok(observability::extract_observability(content)?.errors)
}

pub fn extract_telemetry_patterns(content: &str) -> Result<Vec<TelemetryPattern>> {
    Ok(observability::extract_observability(content)?.telemetry)
}
