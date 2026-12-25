mod backup;
mod cloud;
mod complete;
mod completion_text;
mod fallback_error;
mod gemini;
mod health;
mod ollama;
mod openai;
mod types;
mod util;

pub(crate) use backup::{BOTH_FAILED, backup_names, cloud_key_missing, default_then_backup};
pub use cloud::has_ollama_cloud_fallback;
pub(crate) use cloud::{CloudArm, resolve_cloud_arm};
pub(crate) use complete::complete_attempt;
pub use complete::{
    CompletionText, DEFAULT_CLOUD_FALLBACK_TIMEOUT_SECS, DraftSkip, HARD_DEADLINE_BUFFER_SECS,
    LOCAL_TCP_PRECHECK_CAP_SECS, LoopbackTarget, complete, complete_loopback_only,
    complete_with_first_byte_timeout, complete_with_hard_deadline, configured_cloud_arm_count,
    hard_deadline_secs, has_cloud_fallback, has_cloud_fallback_credentials, is_configured,
    is_first_byte_timeout_error, is_length_stop, loopback_draft_preflight, openrouter_default_base,
    ping_completions, verified_loopback_target,
};
pub(crate) use complete::{
    NO_MODEL_CONFIGURED, allow_cloud_hint, chosen_cloud, configured_local_url,
    named_cloud_without_key, ping_completions_detailed,
};
pub(crate) use fallback_error::failure_text;
pub use fallback_error::{
    compact_completion_error, format_compact_report, format_full_report,
    is_multi_cause_fallback_error, local_cause_is_timeout, sanitize_cause,
};
pub use gemini::{gemini_complete, gemini_complete_unsanitized};
pub(crate) use health::{HealthProbeResult, probe_generation_health};
pub use types::{ChatMessage, CompletionOptions, EndpointKind, EndpointTarget};
pub use util::{
    check_base_url_warnings, completion_target, detect_endpoint_kind, transport_is_timeout,
};

#[cfg(test)]
mod loopback_tests;
#[cfg(test)]
mod tests;
