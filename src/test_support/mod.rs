//! Test-only support shared by unit tests across modules (0614).
//!
//! Compiled only under `#[cfg(test)]` (see `lib.rs`).

pub(crate) mod conn_probe;
pub(crate) mod log_capture;
pub(crate) mod provider_origins;
