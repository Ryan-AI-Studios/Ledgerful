pub mod modes;
pub mod narrative;
pub mod prompt;
pub mod sanitize;
pub mod wrapper;

pub use wrapper::{DEFAULT_GEMINI_TIMEOUT_SECS, run_query};

/// Built-in Gemini models base URL (`…/v1beta/models`).
///
/// Test builds may redirect it to a loopback listener via
/// `crate::test_support::provider_origins::TestProviderOrigins`.
pub(crate) fn api_base() -> String {
    #[cfg(test)]
    {
        if let Some(base) = crate::test_support::provider_origins::gemini_base() {
            return base;
        }
    }
    "https://generativelanguage.googleapis.com/v1beta/models".to_string()
}
