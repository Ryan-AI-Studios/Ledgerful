//! Diagnostic `verify --json` envelopes (0321).
//!
//! Sibling kinds of executed [`VerifyCliJson`]: required `kind`, schemaVersion 1.
//! Do not add `kind` to the plan-execution payload.

use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};

use super::dto::{FastCheckJson, VERIFY_JSON_SCHEMA_VERSION, VerifyBaseJson};
use crate::verify::assurance::ExecutionAssuranceJson;
use crate::verify::selection_evidence::SelectionEvidenceJson;

const BREAK_CAP: usize = 20;
const INVALID_SAMPLE_CAP: usize = 20;

/// Planned dry-run step — never `pass`/`fail`; no duration/exit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyDryRunStepJson {
    pub name: String,
    pub command: String,
    pub status: String,
    /// Planned seconds after the CLI cap. Default so a pre-0408 payload still deserializes.
    #[serde(default)]
    pub timeout_secs: u64,
    /// Planned budget class. Omitted when unset. schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_source: Option<String>,
}

/// `kind: "verifyDryRun"` — not a verification. No `ok`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyDryRunJson {
    pub schema_version: u32,
    pub kind: String,
    pub scope_requested: String,
    pub scope_executed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub refused: bool,
    pub executed: bool,
    pub git_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean_tree: Option<bool>,
    pub prediction_skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prediction_skip_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_steps: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dataset_keys: Option<usize>,
    pub steps: Vec<VerifyDryRunStepJson>,
    /// Changed Rust sources for which the planned fast run knows no test.
    /// Omitted when empty. schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_sources_without_tests: Vec<String>,
    /// Planned assurance. Absent on legacy dry-run payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_assurance: Option<ExecutionAssuranceJson>,
    /// Planned selection evidence (0600). Absent on legacy dry-run payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_evidence: Option<SelectionEvidenceJson>,
    /// What a Deno, Python, Go or Node fast run would cover (0698). Absent on every
    /// other run and on legacy payloads. schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "fastCheck")]
    pub fast_check: Option<FastCheckJson>,
    /// As on `VerifyCliJson` (0874).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_examined_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_examined_paths: Vec<String>,
    /// `baseRef`, `baseCommit` and `baseUsed`. schemaVersion stays 1.
    #[serde(flatten)]
    pub base: Option<VerifyBaseJson>,
}

impl VerifyDryRunJson {
    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string_pretty(self).into_diagnostic()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyHealthToolJson {
    pub name: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyHealthLedgerJson {
    pub clean: bool,
    pub unaudited_count: usize,
    pub stale_pending: bool,
    pub no_impact_report: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyHealthRunnerJson {
    pub selected: String,
    pub nextest_available: bool,
    pub prefer_nextest: bool,
}

/// `kind: "verifyHealth"` — CLI tool/ledger probe (not `GET /api/verify/health`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyHealthJson {
    pub schema_version: u32,
    pub kind: String,
    pub ok: bool,
    pub tools: Vec<VerifyHealthToolJson>,
    pub ledger: VerifyHealthLedgerJson,
    pub runner: VerifyHealthRunnerJson,
}

impl VerifyHealthJson {
    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string_pretty(self).into_diagnostic()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChainBreakKind {
    ExtraGenesis,
    Orphan,
    Fork,
    MissingPrev,
    HashMismatch,
    GenesisHasPrev,
}

impl ChainBreakKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExtraGenesis => "extraGenesis",
            Self::Orphan => "orphan",
            Self::Fork => "fork",
            Self::MissingPrev => "missingPrev",
            Self::HashMismatch => "hashMismatch",
            Self::GenesisHasPrev => "genesisHasPrev",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyChainBreakJson {
    pub tx_id: String,
    pub kind: ChainBreakKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct VerifySignatureTrustJson {
    pub trusted: usize,
    pub unknown_key: usize,
    pub pin_empty: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifySignaturesDimensionJson {
    pub checked: bool,
    pub valid: usize,
    pub invalid: usize,
    pub unsigned: usize,
    pub skipped: usize,
    pub federated_skip: usize,
    pub trust: VerifySignatureTrustJson,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_samples: Vec<String>,
    /// 0841: the entries of another origin than `LOCAL`. Omitted when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_origins: Option<VerifyOtherOriginsJson>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyOtherOriginsJson {
    pub verified: usize,
    pub damaged: usize,
    pub not_checked: VerifyNotCheckedJson,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damaged_samples: Vec<VerifyDamagedEntryJson>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyNotCheckedJson {
    pub unsigned: usize,
    pub author_not_kept: usize,
    pub linked_project: usize,
    pub other_origin: usize,
}

/// A damaged synced entry and the device it came from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyDamagedEntryJson {
    pub tx_id: String,
    pub device: Option<String>,
}

impl VerifySignaturesDimensionJson {
    pub fn unchecked() -> Self {
        Self {
            checked: false,
            valid: 0,
            invalid: 0,
            unsigned: 0,
            skipped: 0,
            federated_skip: 0,
            trust: VerifySignatureTrustJson::default(),
            invalid_samples: Vec::new(),
            other_origins: None,
        }
    }
}

/// Stored chain-head checks. Present only when a stored head exists
/// (`skip_serializing_if` omit-empty). Entry-level `breaks[]` cannot
/// carry these (no `txId`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyChainHeadJson {
    pub signature_valid: bool,
    pub hash_match: bool,
    pub length_match: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyChainDimensionJson {
    pub checked: bool,
    pub linked_entries: i64,
    pub extra_genesis_count: usize,
    pub break_count: usize,
    pub breaks: Vec<VerifyChainBreakJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<VerifyChainHeadJson>,
}

impl VerifyChainDimensionJson {
    pub fn unchecked() -> Self {
        Self {
            checked: false,
            linked_entries: 0,
            extra_genesis_count: 0,
            break_count: 0,
            breaks: Vec::new(),
            head: None,
        }
    }
}

pub use crate::ledger::chain_checkpoint::CheckpointResultKind;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCheckpointJson {
    pub compared: bool,
    pub mode: String,
    pub result: CheckpointResultKind,
}

/// Headline and axis tokens for `verifySignatures.assurance`.
///
/// `NotRequested` is the deserialize default. A missing `assurance` key
/// reads as not requested on every field. Live emit always writes the object.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum AssuranceState {
    Pass,
    Fail,
    #[default]
    NotRequested,
    NotEstablished,
    Unpinned,
    UnknownSigner,
}

/// Always-present assurance beside `ok`. `ok` stays exit 0.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct VerifyAssuranceJson {
    pub status: AssuranceState,
    pub validity: AssuranceState,
    pub trust: AssuranceState,
    pub chain: AssuranceState,
    pub checkpoint: AssuranceState,
}

/// `kind: "verifySignatures"` — dimensions plus always-present `assurance`.
/// `ok` ⇔ exit 0.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifySignaturesJson {
    pub schema_version: u32,
    pub kind: String,
    pub ok: bool,
    pub exit_code: i32,
    pub strict: bool,
    pub signatures: VerifySignaturesDimensionJson,
    pub chain: VerifyChainDimensionJson,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<VerifyCheckpointJson>,
    /// Present only for `verify --signatures --chain --accept-adoption`.
    /// schemaVersion stays 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adoption: Option<VerifyAdoptionJson>,
    /// Always written. A missing key deserializes as `notRequested` on every field.
    #[serde(default)]
    pub assurance: VerifyAssuranceJson,
}

/// Adoption acceptance beside strict chain verification (0417).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyAdoptionJson {
    pub accepted: bool,
    pub adopted_count: usize,
    pub unresolved_count: usize,
    pub historical_continuity: String,
    pub manifest_digest: String,
}

impl VerifySignaturesJson {
    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string_pretty(self).into_diagnostic()
    }
}

/// Cap + sort chain breaks by `txId` (full `break_count` kept separately).
pub fn cap_sorted_breaks(mut breaks: Vec<VerifyChainBreakJson>) -> Vec<VerifyChainBreakJson> {
    breaks.sort_by(|a, b| {
        a.tx_id
            .cmp(&b.tx_id)
            .then_with(|| a.kind.as_str().cmp(b.kind.as_str()))
    });
    breaks.truncate(BREAK_CAP);
    breaks
}

/// First 20 invalid/unsigned-fail txIds, sorted.
pub fn cap_sorted_invalid_samples(mut tx_ids: Vec<String>) -> Vec<String> {
    tx_ids.sort();
    tx_ids.dedup();
    tx_ids.truncate(INVALID_SAMPLE_CAP);
    tx_ids
}

/// The first 20 damaged synced entries, by `txId`.
pub fn cap_sorted_damaged_samples(
    mut entries: Vec<(String, Option<String>)>,
) -> Vec<VerifyDamagedEntryJson> {
    entries.sort();
    entries.dedup();
    entries.truncate(INVALID_SAMPLE_CAP);
    entries
        .into_iter()
        .map(|(tx_id, device)| VerifyDamagedEntryJson { tx_id, device })
        .collect()
}

pub fn verify_dry_run_kind() -> String {
    "verifyDryRun".to_string()
}

pub fn verify_health_kind() -> String {
    "verifyHealth".to_string()
}

pub fn verify_signatures_kind() -> String {
    "verifySignatures".to_string()
}

pub fn diagnostic_schema_version() -> u32 {
    VERIFY_JSON_SCHEMA_VERSION
}

/// Pure assurance over a finished `verifySignatures` payload.
///
/// Does not walk the ledger, does not change `ok` or `exit_code`, and does
/// not call `request_exit`. Call again after adoption mutates `ok` and breaks.
pub fn signature_assurance(payload: &VerifySignaturesJson) -> VerifyAssuranceJson {
    let validity = if !payload.signatures.checked {
        AssuranceState::NotRequested
    } else if payload.signatures.invalid > 0 || payload.signatures.unsigned > 0 {
        AssuranceState::Fail
    } else {
        AssuranceState::Pass
    };

    let trust = if !payload.signatures.checked {
        AssuranceState::NotRequested
    } else if payload.signatures.trust.pin_empty {
        AssuranceState::Unpinned
    } else if payload.signatures.trust.unknown_key > 0 {
        AssuranceState::UnknownSigner
    } else {
        AssuranceState::Pass
    };

    let head_fail = payload
        .chain
        .head
        .as_ref()
        .is_some_and(|head| !head.signature_valid || !head.hash_match || !head.length_match);
    let missing_head = payload.chain.head.is_none() && payload.chain.linked_entries > 0;
    let chain_fail = payload.chain.break_count > 0 || head_fail || missing_head;
    let chain = if !payload.chain.checked {
        AssuranceState::NotRequested
    } else if chain_fail {
        AssuranceState::Fail
    } else if payload.adoption.as_ref().is_some_and(|item| item.accepted) {
        AssuranceState::NotEstablished
    } else {
        AssuranceState::Pass
    };

    let checkpoint = match payload.checkpoint.as_ref() {
        None => AssuranceState::NotRequested,
        Some(item) if item.result.is_pass() => AssuranceState::Pass,
        Some(_) => AssuranceState::Fail,
    };

    let dimension_ran =
        payload.signatures.checked || payload.chain.checked || payload.checkpoint.is_some();
    let status = if !payload.ok {
        AssuranceState::Fail
    } else if payload.adoption.as_ref().is_some_and(|item| item.accepted) {
        AssuranceState::NotEstablished
    } else if payload.signatures.checked && payload.signatures.trust.pin_empty {
        AssuranceState::Unpinned
    } else if payload.signatures.checked
        && !payload.signatures.trust.pin_empty
        && payload.signatures.trust.unknown_key > 0
    {
        AssuranceState::UnknownSigner
    } else if !dimension_ran {
        AssuranceState::NotRequested
    } else {
        AssuranceState::Pass
    };

    VerifyAssuranceJson {
        status,
        validity,
        trust,
        chain,
        checkpoint,
    }
}

/// Shared mix-refuse for dispatch (first) and execute (health+dry-run).
pub fn refuse_mixed_verify_diagnostics(
    health: bool,
    dry_run: bool,
    signatures: bool,
    chain: bool,
    against_export: bool,
) -> Result<()> {
    let evidence = signatures || chain || against_export;
    if health && dry_run {
        return Err(miette::miette!(
            "verify --health cannot be combined with --dry-run"
        ));
    }
    if health && evidence {
        return Err(miette::miette!(
            "verify --health cannot be combined with --signatures, --chain, or --against-export"
        ));
    }
    if dry_run && evidence {
        return Err(miette::miette!(
            "verify --dry-run cannot be combined with --signatures, --chain, or --against-export"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod diagnostic_dto_tests {
    use super::*;

    #[test]
    fn executed_verify_cli_json_still_has_no_kind() {
        use crate::commands::verify::test_support::{
            fixture_assurance, sample_report, sample_result,
        };
        use crate::commands::verify::{VERIFY_JSON_SCHEMA_VERSION, VerifyCliJson};
        use crate::verify::plan::VerifyScope;

        let report = sample_report(vec![sample_result("cargo test", 0)], None);
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Full,
            None,
            fixture_assurance(&report),
        );
        let json = payload.to_json_string().unwrap();
        assert_eq!(payload.schema_version, VERIFY_JSON_SCHEMA_VERSION);
        assert!(
            !json.contains("\"kind\""),
            "executed VerifyCliJson must not grow kind: {json}"
        );
    }

    #[test]
    fn dry_run_json_locks_kind_executed_false_no_ok() {
        let payload = VerifyDryRunJson {
            schema_version: diagnostic_schema_version(),
            kind: verify_dry_run_kind(),
            scope_requested: "fast".into(),
            scope_executed: "fast".into(),
            fallback_reason: None,
            refused: false,
            executed: false,
            git_available: true,
            clean_tree: Some(true),
            prediction_skipped: true,
            prediction_skip_reason: Some("cleanTree".into()),
            matched_steps: None,
            dataset_keys: None,
            steps: vec![VerifyDryRunStepJson {
                name: "fmt".into(),
                command: "cargo fmt --all -- --check".into(),
                status: "planned".into(),
                timeout_secs: 60,
                budget_source: None,
            }],
            changed_sources_without_tests: Vec::new(),
            execution_assurance: None,
            selection_evidence: None,
            fast_check: None,
            not_examined_count: None,
            not_examined_paths: Vec::new(),
            base: None,
        };
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"kind\": \"verifyDryRun\""));
        assert!(json.contains("\"executed\": false"));
        assert!(json.contains("\"gitAvailable\": true"));
        assert!(json.contains("\"cleanTree\": true"));
        assert!(json.contains("\"predictionSkipped\": true"));
        assert!(!json.contains("\"ok\""), "dry-run must not emit ok: {json}");
        assert!(!json.contains("durationMs"), "{json}");
        assert!(!json.contains("exitCode"), "{json}");
        assert!(json.contains("\"timeoutSecs\""), "{json}");
        assert!(
            !json.contains("budgetSource"),
            "unset budgetSource stays omitted: {json}"
        );
        assert!(json.contains("\"status\": \"planned\""));
        assert!(!json.contains("matchedSteps"));
        assert!(!json.contains("datasetKeys"));
        assert!(!json.contains("fallbackReason"));
    }

    #[test]
    fn dry_run_omits_clean_tree_when_git_unavailable() {
        let payload = VerifyDryRunJson {
            schema_version: 1,
            kind: verify_dry_run_kind(),
            scope_requested: "fast".into(),
            scope_executed: "fast".into(),
            fallback_reason: None,
            refused: false,
            executed: false,
            git_available: false,
            clean_tree: None,
            prediction_skipped: false,
            prediction_skip_reason: None,
            matched_steps: None,
            dataset_keys: None,
            steps: vec![],
            changed_sources_without_tests: Vec::new(),
            execution_assurance: None,
            selection_evidence: None,
            fast_check: None,
            not_examined_count: None,
            not_examined_paths: Vec::new(),
            base: None,
        };
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"gitAvailable\": false"));
        assert!(
            !json.contains("cleanTree"),
            "omit cleanTree when git unavailable: {json}"
        );
        assert!(json.contains("\"predictionSkipped\": false"));
    }

    #[test]
    fn selection_evidence_dry_run_json_additive() {
        use crate::verify::plan::{PlanSource, VerificationStep, VerifyScope};
        use crate::verify::selection_evidence::{
            PredictionState, SelectionEvidenceInputs, build_selection_evidence,
        };
        let steps = vec![VerificationStep {
            command: "cargo fmt --all -- --check".into(),
            timeout_secs: 60,
            description: "fmt".into(),
            shell: false,
            budget_source: None,
        }];
        let evidence = build_selection_evidence(SelectionEvidenceInputs {
            planned_steps: &steps,
            results: &[],
            plan_source: Some(PlanSource::AutoPolicy),
            manual_requested: false,
            preview: true,
            refused: false,
            scope_requested: VerifyScope::Fast,
            fallback_reason: None,
            prediction_state: PredictionState::Skipped,
            warning_count: 0,
            impact_freshness: None,
        });
        let mut payload = VerifyDryRunJson {
            schema_version: diagnostic_schema_version(),
            kind: verify_dry_run_kind(),
            scope_requested: "fast".into(),
            scope_executed: "fast".into(),
            fallback_reason: None,
            refused: false,
            executed: false,
            git_available: true,
            clean_tree: Some(true),
            prediction_skipped: true,
            prediction_skip_reason: Some("cleanTree".into()),
            matched_steps: None,
            dataset_keys: None,
            steps: vec![],
            changed_sources_without_tests: Vec::new(),
            execution_assurance: None,
            selection_evidence: None,
            fast_check: None,
            not_examined_count: None,
            not_examined_paths: Vec::new(),
            base: None,
        };
        let absent = payload.to_json_string().unwrap();
        assert!(!absent.contains("selectionEvidence"), "{absent}");
        let legacy: VerifyDryRunJson = serde_json::from_str(&absent).unwrap();
        assert!(legacy.selection_evidence.is_none());

        payload.selection_evidence = Some(evidence);
        let present = payload.to_json_string().unwrap();
        let value: serde_json::Value = serde_json::from_str(&present).unwrap();
        assert_eq!(value["kind"], "verifyDryRun");
        assert!(value.get("ok").is_none(), "dry-run has no ok: {present}");
        assert_eq!(value["selectionEvidence"]["schemaVersion"], 1);
        assert_eq!(value["selectionEvidence"]["steps"][0]["state"], "planned");
        assert_eq!(value["selectionEvidence"]["prediction"]["state"], "skipped");
        assert_eq!(present, payload.to_json_string().unwrap());
    }

    #[test]
    fn fast_check_dry_run_json_is_absent_by_default_and_additive() {
        let mut payload = VerifyDryRunJson {
            schema_version: diagnostic_schema_version(),
            kind: verify_dry_run_kind(),
            scope_requested: "fast".into(),
            scope_executed: "fast".into(),
            fallback_reason: None,
            refused: false,
            executed: false,
            git_available: true,
            clean_tree: Some(true),
            prediction_skipped: true,
            prediction_skip_reason: Some("cleanTree".into()),
            matched_steps: None,
            dataset_keys: None,
            steps: vec![],
            changed_sources_without_tests: Vec::new(),
            execution_assurance: None,
            selection_evidence: None,
            fast_check: None,
            not_examined_count: None,
            not_examined_paths: Vec::new(),
            base: None,
        };
        let absent = payload.to_json_string().unwrap();
        assert!(!absent.contains("fastCheck"), "{absent}");
        let legacy: VerifyDryRunJson = serde_json::from_str(&absent).unwrap();
        assert!(legacy.fast_check.is_none());

        payload.fast_check = Some(
            serde_json::from_str(
                r#"{"language":"python","coverage":"none","reason":"no-examined-changes","state":"planned","checkCount":0}"#,
            )
            .unwrap(),
        );
        let present = payload.to_json_string().unwrap();
        let value: serde_json::Value = serde_json::from_str(&present).unwrap();
        assert_eq!(value["kind"], "verifyDryRun");
        assert!(value.get("ok").is_none(), "dry-run has no ok: {present}");
        assert_eq!(value["fastCheck"]["coverage"], "none");
        assert_eq!(value["fastCheck"]["state"], "planned");
        assert_eq!(present, payload.to_json_string().unwrap());
    }

    #[test]
    fn health_ok_is_tools_only() {
        let payload = VerifyHealthJson {
            schema_version: 1,
            kind: verify_health_kind(),
            ok: true,
            tools: vec![
                VerifyHealthToolJson {
                    name: "cargo".into(),
                    available: true,
                    hint: None,
                },
                VerifyHealthToolJson {
                    name: "git".into(),
                    available: true,
                    hint: None,
                },
            ],
            ledger: VerifyHealthLedgerJson {
                clean: false,
                unaudited_count: 1,
                stale_pending: false,
                no_impact_report: false,
            },
            runner: VerifyHealthRunnerJson {
                selected: "cargoTest".into(),
                nextest_available: true,
                prefer_nextest: false,
            },
        };
        assert!(payload.ok, "ledger NOTE must not flip ok");
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"kind\": \"verifyHealth\""));
        assert!(!json.contains("\"hint\""));
    }

    #[test]
    fn signatures_exit_code_on_diagnostic_only() {
        let payload = VerifySignaturesJson {
            schema_version: 1,
            kind: verify_signatures_kind(),
            ok: false,
            exit_code: 1,
            strict: false,
            signatures: VerifySignaturesDimensionJson {
                checked: true,
                valid: 2,
                invalid: 0,
                unsigned: 0,
                skipped: 0,
                federated_skip: 0,
                trust: VerifySignatureTrustJson {
                    trusted: 0,
                    unknown_key: 2,
                    pin_empty: true,
                },
                invalid_samples: vec![],
                other_origins: None,
            },
            chain: VerifyChainDimensionJson {
                checked: true,
                linked_entries: 0,
                extra_genesis_count: 2,
                break_count: 2,
                breaks: vec![VerifyChainBreakJson {
                    tx_id: "aaaa".into(),
                    kind: ChainBreakKind::ExtraGenesis,
                }],
                head: None,
            },
            checkpoint: None,
            adoption: None,
            assurance: VerifyAssuranceJson {
                status: AssuranceState::Fail,
                validity: AssuranceState::Pass,
                trust: AssuranceState::Unpinned,
                chain: AssuranceState::Fail,
                checkpoint: AssuranceState::NotRequested,
            },
        };
        assert_eq!(payload.assurance, signature_assurance(&payload));
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"kind\": \"verifySignatures\""));
        assert!(json.contains("\"exitCode\": 1"));
        assert!(json.contains("\"extraGenesis\""));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            value.get("checkpoint").is_none(),
            "top-level checkpoint stays omitted: {json}"
        );
        assert!(!json.contains("invalidSamples"));
        assert!(!json.contains("\"head\""));
        assert!(json.contains("\"strict\": false"));
        assert_eq!(value["assurance"]["status"], "fail");
    }

    #[test]
    fn chain_head_omit_empty_serializes_three_bools() {
        let with_head = VerifyChainDimensionJson {
            checked: true,
            linked_entries: 1,
            extra_genesis_count: 0,
            break_count: 0,
            breaks: vec![],
            head: Some(VerifyChainHeadJson {
                signature_valid: false,
                hash_match: true,
                length_match: true,
            }),
        };
        let json = serde_json::to_string_pretty(&with_head).unwrap();
        assert!(json.contains("\"signatureValid\": false"));
        assert!(json.contains("\"hashMatch\": true"));
        assert!(json.contains("\"lengthMatch\": true"));
        let without = VerifyChainDimensionJson::unchecked();
        let omitted = serde_json::to_string(&without).unwrap();
        assert!(!omitted.contains("head"), "{omitted}");
    }

    #[test]
    fn cap_breaks_sorts_by_tx_id() {
        let capped = cap_sorted_breaks(vec![
            VerifyChainBreakJson {
                tx_id: "z".into(),
                kind: ChainBreakKind::Orphan,
            },
            VerifyChainBreakJson {
                tx_id: "a".into(),
                kind: ChainBreakKind::Fork,
            },
        ]);
        assert_eq!(capped[0].tx_id, "a");
        assert_eq!(capped[1].tx_id, "z");
    }

    #[test]
    fn refuse_mixed_verify_diagnostics_matrix() {
        assert!(refuse_mixed_verify_diagnostics(true, true, false, false, false).is_err());
        assert!(refuse_mixed_verify_diagnostics(true, false, true, false, false).is_err());
        assert!(refuse_mixed_verify_diagnostics(false, true, false, true, false).is_err());
        assert!(refuse_mixed_verify_diagnostics(false, false, true, false, false).is_ok());
    }

    #[test]
    fn legacy_dry_run_without_assurance_stays_absent() {
        let legacy = r#"{
            "schemaVersion": 1,
            "kind": "verifyDryRun",
            "scopeRequested": "fast",
            "scopeExecuted": "fast",
            "refused": false,
            "executed": false,
            "gitAvailable": true,
            "predictionSkipped": false,
            "steps": []
        }"#;
        let parsed: VerifyDryRunJson = serde_json::from_str(legacy).unwrap();
        assert!(parsed.execution_assurance.is_none());
        let round = serde_json::to_string(&parsed).unwrap();
        assert!(!round.contains("executionAssurance"));

        let produced = r#"{
            "schemaVersion": 1,
            "kind": "verifyDryRun",
            "scopeRequested": "fast",
            "scopeExecuted": "fast",
            "refused": false,
            "executed": false,
            "gitAvailable": true,
            "predictionSkipped": false,
            "steps": [],
            "executionAssurance": {
                "schemaVersion": 1,
                "planSource": "manual",
                "execution": "planned",
                "plannedSteps": 1,
                "recordedSteps": 0,
                "passedSteps": 0,
                "failedSteps": 0,
                "testCommandEvidence": "not-invoked",
                "testCasesRun": null,
                "testCaseCountStatus": "unavailable",
                "selectionCompleteness": "not-established",
                "exclusionsStatus": "not-inventoried",
                "limitationCodes": ["case-counts-not-collected"]
            }
        }"#;
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OldDryRun {
            kind: String,
            executed: bool,
        }
        let old: OldDryRun = serde_json::from_str(produced).unwrap();
        assert_eq!(old.kind, "verifyDryRun");
        assert!(!old.executed);
        let current: VerifyDryRunJson = serde_json::from_str(produced).unwrap();
        assert!(current.execution_assurance.is_some());
    }
}
