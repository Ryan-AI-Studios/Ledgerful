//! `ledgerful verify` command barrel (0251: `execute_verify` lives in `execute.rs`).
//!
//! Public path stays `crate::commands::verify`.

mod diagnostic;
mod dto;
mod execute;
mod health;
mod mapping;
mod pre_push;
mod signatures;

pub use diagnostic::{
    CheckpointResultKind, VerifyChainBreakJson, VerifyChainDimensionJson, VerifyCheckpointJson,
    VerifyDamagedEntryJson, VerifyDryRunJson, VerifyDryRunStepJson, VerifyHealthJson,
    VerifyHealthLedgerJson, VerifyHealthRunnerJson, VerifyHealthToolJson, VerifyNotCheckedJson,
    VerifyOtherOriginsJson, VerifySignatureTrustJson, VerifySignaturesDimensionJson,
    VerifySignaturesJson, refuse_mixed_verify_diagnostics,
};
pub use dto::{
    FastCheckJson, FastCheckStepJson, VERIFY_JSON_SCHEMA_VERSION, VerifyBaseJson, VerifyCliJson,
    VerifyCliStepJson, step_status_from_exit_code,
};
pub(crate) use execute::AttemptPayload;
pub use execute::{ExecuteVerifyOpts, execute_verify};
pub(crate) use execute::{execute_verify_with_capture_request, isolated_capture_preview};
pub use mapping::{MappedTest, TestMappingState, explain_test_mappings};
pub use signatures::{
    SigEntryClass, SigEntryStream, SignatureAggregateCounts, class_for_sig_entry,
    enumerate_invalid_ledger_entries, enumerate_invalid_ledger_entries_with_policy,
    format_signature_success_line_colored, sig_entry_stream, sig_exit, tally_signature_classes,
    verify_ledger_signatures, verify_ledger_signatures_with_options,
    verify_ledger_signatures_with_options_and_adoption,
};

/// PATH probe for cargo-nextest (0321). Thin wrapper — do not import `health`.
pub fn nextest_on_path() -> bool {
    health::check_executable_exists("cargo-nextest")
}

#[cfg(test)]
mod test_support;
