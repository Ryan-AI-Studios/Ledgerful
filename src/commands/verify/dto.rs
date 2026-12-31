use crate::verify::assurance::ExecutionAssuranceJson;
use crate::verify::plan::VerifyScope;
use crate::verify::results::{VerificationReport, VerificationResult};
use crate::verify::selection_evidence::SelectionEvidenceJson;
use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};

/// Stable schema version for `verify --json` CLI wire contract (track 0093).
/// Distinct from the persisted `VerificationReport` / `latest-verify.json`.
pub const VERIFY_JSON_SCHEMA_VERSION: u32 = 1;

/// What `verify --base-ref` compared with. Present only when the option was given.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyBaseJson {
    /// The ref as it was given.
    pub base_ref: String,
    /// The merge base of that ref and `HEAD`.
    pub base_commit: String,
    /// `false` when `[[verify.steps]]` decided the plan. Omitted otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_used: Option<bool>,
}

/// Versioned machine-readable payload for `ledgerful verify --json`.
/// Built *from* `VerificationReport` — does not extend the persisted report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCliJson {
    pub schema_version: u32,
    pub ok: bool,
    pub scope_requested: String,
    pub scope_executed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// Plan order (probability-ordered), not sorted alphabetically.
    pub steps: Vec<VerifyCliStepJson>,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tx_id: Option<String>,
    /// Count of plan steps whose step key was present in the Bayesian
    /// probability map (0140). Omitted when ordering was not attempted.
    /// schemaVersion stays **1** (additive optional field).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_steps: Option<usize>,
    /// Changed Rust test files whose tests a fast run did not all run: ignored,
    /// or outside the nextest `default-filter`. Omitted when empty.
    /// schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_tests_not_run: Vec<String>,
    /// Changed Rust sources for which a fast run knows no test. Omitted when
    /// empty. schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_sources_without_tests: Vec<String>,
    /// Which commands recorded results. Absent on legacy payloads (unknown),
    /// never a fabricated pass. schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_assurance: Option<ExecutionAssuranceJson>,
    /// How the run was assembled and what could not be proven (0600). Not
    /// `executionAssurance`. Absent on legacy payloads. schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_evidence: Option<SelectionEvidenceJson>,
    /// What a Deno, Python, Go or Node fast run covered (0698). Not the verdict: read
    /// `ok` for that. Absent on every other run and on legacy payloads.
    /// schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "fastCheck")]
    pub fast_check: Option<FastCheckJson>,
    /// Changed files that no check of a passing fast run covers, where no
    /// `fastCheck` says so (0874). At most 20 paths; `notExaminedCount` counts
    /// all. Omitted when there is none. schemaVersion stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_examined_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_examined_paths: Vec<String>,
    /// `baseRef`, `baseCommit` and `baseUsed`. schemaVersion stays 1.
    #[serde(flatten)]
    pub base: Option<VerifyBaseJson>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCliStepJson {
    pub name: String,
    pub command: String,
    /// `"pass"` when `exitCode == 0`, else `"fail"`. Defined once so it cannot
    /// disagree with `ok`.
    pub status: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_detail: Option<String>,
    /// Best-effort formatter paths (0121). Omitted when empty / pass.
    /// `schemaVersion` stays **1** (additive optional field).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_paths: Option<Vec<String>>,
}

/// One check named in `fastCheck` (0698). `description` is the planned step
/// description; on `checksRan` it is present only when the run recorded exactly
/// as many results as the plan has steps and the command at that position
/// equals the planned command. After a run that stopped early it is omitted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FastCheckStepJson {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Coverage of a Deno, Python, Go or Node fast run (0698). `coverage` says how much
/// of the changed set the plan covered; it is not the verdict.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FastCheckJson {
    /// `deno`, `python`, `go` or `node`.
    pub language: String,
    /// `checks`, `partly-checked`, `whitespace-only`, `none` or `incomplete`.
    pub coverage: String,
    /// Only when `coverage` is `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `ran` on an executed payload, `planned` on a dry-run payload.
    pub state: String,
    pub check_count: usize,
    /// Executed payload only: the recorded commands, in the order they ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks_ran: Vec<FastCheckStepJson>,
    /// Dry-run payload only: the planned steps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks_planned: Vec<FastCheckStepJson>,
    /// Executed payload only: planned checks never started after a timeout.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks_not_run: Vec<FastCheckStepJson>,
    /// Total documents or images left without a test or lint step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unchecked_count: Option<usize>,
    /// The first 20 of them, sorted, raw (not escaped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unchecked_paths: Vec<String>,
    /// `deno-format` and `deno-lint` when changed script files exist but none is on disk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_checks: Vec<String>,
    /// `false` when the plan has steps and the run could not list the current
    /// changes (the live change list failed, so the plan may have been built
    /// from a saved snapshot or without a packet). A run with no steps omits
    /// the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_listed: Option<bool>,
}

/// Derive step status from exit code — single definition for DoD-10.
pub fn step_status_from_exit_code(exit_code: i32) -> &'static str {
    if exit_code == 0 { "pass" } else { "fail" }
}

impl VerifyCliJson {
    /// Build the CLI wire payload from a completed `VerificationReport`.
    ///
    /// Three-way `scope_executed` (0135):
    /// - `plan.refused` → `"refused"`
    /// - else `fallback_reason.is_some()` → `"full"`
    /// - else requested scope string
    ///
    /// `ok` is false when refused (vacuous-pass guard: empty results would
    /// otherwise make `overall_pass` true).
    ///
    /// `matched_steps` is the Bayesian apply hit count (0140); pass `None`
    /// when ordering was not attempted (no history / cold-start / no storage).
    pub fn from_report(
        report: &VerificationReport,
        scope_requested: VerifyScope,
        matched_steps: Option<usize>,
        execution_assurance: ExecutionAssuranceJson,
    ) -> Self {
        let plan = report.plan.as_ref();
        let refused = plan.is_some_and(|p| p.refused);
        let fallback_reason = plan.and_then(|p| p.fallback_reason.clone());
        let scope_executed = if refused {
            "refused".to_string()
        } else if fallback_reason.is_some() {
            "full".to_string()
        } else {
            scope_requested.to_string()
        };

        let steps: Vec<VerifyCliStepJson> = if refused {
            Vec::new()
        } else {
            report
                .results
                .iter()
                .map(VerifyCliStepJson::from_result)
                .collect()
        };

        Self {
            schema_version: VERIFY_JSON_SCHEMA_VERSION,
            // Belt-and-suspenders: refuse must never report ok:true even if
            // results is empty (vacuous `.all()` is true).
            ok: report.overall_pass && !refused,
            scope_requested: scope_requested.to_string(),
            scope_executed,
            fallback_reason,
            steps,
            timestamp: report.timestamp.clone(),
            tx_id: report.tx_id.clone(),
            matched_steps,
            changed_tests_not_run: plan
                .map(crate::verify::plan::changed_tests_not_run)
                .unwrap_or_default(),
            changed_sources_without_tests: plan
                .map(crate::verify::plan::changed_sources_without_tests)
                .unwrap_or_default(),
            execution_assurance: Some(execution_assurance),
            selection_evidence: None,
            fast_check: None,
            not_examined_count: None,
            not_examined_paths: Vec::new(),
            base: None,
        }
    }

    /// Attach the 0600 selection evidence packet. `from_report` keeps its
    /// signature; this is the only way the field is populated.
    pub fn with_selection_evidence(mut self, evidence: SelectionEvidenceJson) -> Self {
        self.selection_evidence = Some(evidence);
        self
    }

    /// Attach the 0698 `fastCheck` object. `from_report` keeps its signature.
    pub fn with_fast_check(mut self, fast_check: FastCheckJson) -> Self {
        self.fast_check = Some(fast_check);
        self
    }

    /// Serialize deterministically for agent consumers (pretty JSON).
    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string_pretty(self).into_diagnostic()
    }
}

impl VerifyCliStepJson {
    pub fn from_result(result: &VerificationResult) -> Self {
        let status = step_status_from_exit_code(result.exit_code).to_string();
        let failure_detail = if result.exit_code != 0 {
            Some(crate::verify::fail_block::failure_detail_from_result(
                result,
            ))
        } else {
            None
        };
        let failed_paths = if result.exit_code != 0 {
            let paths = crate::verify::fail_block::extract_formatter_paths(
                &result.command,
                &result.stdout_summary,
                &result.stderr_summary,
            );
            if paths.is_empty() { None } else { Some(paths) }
        } else {
            None
        };
        // Prefer description-like name from command; command is the full string.
        let name = crate::verify::fail_block::step_name_from_command(&result.command);
        Self {
            name,
            command: result.command.clone(),
            status,
            exit_code: result.exit_code,
            duration_ms: result.duration_ms,
            failure_detail,
            failed_paths,
        }
    }
}

#[cfg(test)]
mod verify_cli_json_tests {
    use super::*;
    use crate::verify::plan::{PlanSource, VerificationPlan};
    use crate::verify::results::VerificationReport;

    use super::super::test_support::{
        fixture_assurance, sample_report, sample_report_with_refused, sample_result,
    };

    #[test]
    fn schema_version_and_ok_from_report() {
        let report = sample_report(vec![sample_result("cargo test", 0)], None);
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Full,
            None,
            fixture_assurance(&report),
        );
        assert_eq!(payload.schema_version, VERIFY_JSON_SCHEMA_VERSION);
        assert!(payload.ok);
        assert_eq!(payload.scope_requested, "full");
        assert_eq!(payload.scope_executed, "full");
        assert!(payload.fallback_reason.is_none());
        assert_eq!(payload.steps.len(), 1);
        assert_eq!(payload.steps[0].status, "pass");
        assert_eq!(payload.steps[0].exit_code, 0);
        assert!(payload.steps[0].failure_detail.is_none());
        assert!(payload.matched_steps.is_none());
    }

    #[test]
    fn fallback_sets_scope_executed_full() {
        let report = sample_report(
            vec![sample_result("cargo test", 0)],
            Some("fast scope unavailable — empty test_mapping; running full"),
        );
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert_eq!(payload.scope_requested, "fast");
        assert_eq!(payload.scope_executed, "full");
        assert!(payload.fallback_reason.as_ref().unwrap().contains("empty"));
    }

    #[test]
    fn refused_sets_scope_executed_refused_ok_false_empty_steps() {
        let report = sample_report_with_refused(
            vec![],
            Some("fast scope unavailable — test_mapping is stale or empty; refusing full suite"),
            true,
        );
        // Vacuous overall_pass on empty results would be true without the force.
        assert!(!report.overall_pass || report.results.is_empty());
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert!(!payload.ok, "refused must never report ok:true");
        assert_eq!(payload.scope_requested, "fast");
        assert_eq!(payload.scope_executed, "refused");
        assert!(payload.steps.is_empty());
        assert!(
            payload
                .fallback_reason
                .as_ref()
                .unwrap()
                .contains("refusing full suite")
        );
    }

    #[test]
    fn refused_guards_vacuous_overall_pass_in_from_report() {
        // Even if overall_pass is left true on empty results, from_report forces ok:false.
        let plan = VerificationPlan {
            source: Some(PlanSource::AutoPolicy),
            steps: vec![],
            fallback_reason: Some(
                "fast scope unavailable — no mappings; refusing full suite".into(),
            ),
            refused: true,
        };
        let mut report = VerificationReport::new(Some(plan), vec![]);
        report.timestamp = "2026-01-01T00:00:00Z".into();
        // Vacuous .all() on empty results is true — the bug 0135 guards against.
        assert!(report.overall_pass);
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert!(!payload.ok);
        assert_eq!(payload.scope_executed, "refused");
        assert!(payload.steps.is_empty());
    }

    #[test]
    fn ok_false_when_step_fails_and_status_agrees() {
        let report = sample_report(
            vec![
                sample_result("cargo fmt", 0),
                sample_result("cargo clippy", 1),
            ],
            None,
        );
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert!(!payload.ok);
        assert_eq!(payload.steps[0].status, "pass");
        assert_eq!(payload.steps[1].status, "fail");
        assert_eq!(payload.steps[1].failure_detail.as_deref(), Some("boom"));
        // DoD-10: ok == all steps pass == (would be exit 0)
        assert_eq!(payload.ok, payload.steps.iter().all(|s| s.exit_code == 0));
    }

    #[test]
    fn failed_paths_additive_on_fmt_fail_schema_v1() {
        let mut result = sample_result("cargo fmt --all -- --check", 1);
        result.stderr_summary = "Diff in src/lib.rs:\nDiff in src/main.rs:\n".into();
        let report = sample_report(vec![result], None);
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert_eq!(payload.schema_version, 1);
        assert!(!payload.ok);
        let paths = payload.steps[0].failed_paths.as_ref().expect("paths");
        assert_eq!(
            paths,
            &vec!["src/lib.rs".to_string(), "src/main.rs".to_string()]
        );
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"failedPaths\""));
        assert!(json.contains("src/lib.rs"));
        // Pass steps omit the field.
        let pass_report = sample_report(vec![sample_result("cargo test", 0)], None);
        let pass = VerifyCliJson::from_report(
            &pass_report,
            VerifyScope::Full,
            None,
            fixture_assurance(&pass_report),
        );
        assert!(pass.steps[0].failed_paths.is_none());
        assert!(!pass.to_json_string().unwrap().contains("failedPaths"));
    }

    #[test]
    fn matched_steps_additive_schema_v1() {
        let report = sample_report(vec![sample_result("cargo test", 0)], None);
        let with = VerifyCliJson::from_report(
            &report,
            VerifyScope::Full,
            Some(2),
            fixture_assurance(&report),
        );
        assert_eq!(with.schema_version, 1);
        assert_eq!(with.matched_steps, Some(2));
        let json = with.to_json_string().unwrap();
        assert!(json.contains("\"matchedSteps\": 2"));
        let without = VerifyCliJson::from_report(
            &report,
            VerifyScope::Full,
            None,
            fixture_assurance(&report),
        );
        assert!(without.matched_steps.is_none());
        assert!(!without.to_json_string().unwrap().contains("matchedSteps"));
        // Vacuous honesty: matched_steps=0 still serializes (ordering ran, zero hits).
        let zero = VerifyCliJson::from_report(
            &report,
            VerifyScope::Full,
            Some(0),
            fixture_assurance(&report),
        );
        assert_eq!(zero.matched_steps, Some(0));
        assert!(
            zero.to_json_string()
                .unwrap()
                .contains("\"matchedSteps\": 0")
        );
    }

    #[test]
    fn non_code_cheap_json_scope_executed_fast_no_fallback() {
        // DoD-6: NonCodeCheap (fallback_reason=None, refused=false, fmt+clippy)
        // must keep scopeExecuted fast. schemaVersion stays 1.
        let report = sample_report(
            vec![
                sample_result("cargo fmt --all -- --check", 0),
                sample_result(
                    "cargo clippy --all-targets --all-features -- -D warnings",
                    0,
                ),
            ],
            None,
        );
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert_eq!(payload.schema_version, 1);
        assert_eq!(payload.schema_version, VERIFY_JSON_SCHEMA_VERSION);
        assert_eq!(payload.scope_requested, "fast");
        assert_eq!(payload.scope_executed, "fast");
        assert!(payload.fallback_reason.is_none());
        let json = payload.to_json_string().unwrap();
        assert!(
            !json.contains("fallbackReason"),
            "skip_serializing_if must omit fallbackReason: {json}"
        );
        assert!(json.contains("\"schemaVersion\": 1"));
        assert!(payload.ok);
    }

    #[test]
    fn format_fail_block_header_from_report() {
        let mut result = sample_result("cargo fmt --all -- --check", 1);
        result.stderr_summary = "Diff in a.rs:\n".into();
        let report = sample_report(vec![result], None);
        let block =
            crate::verify::fail_block::format_fail_block_from_report(&report).expect("fail block");
        assert!(block.starts_with("[Ledgerful] verify failed\n"));
        assert!(block.contains("exitCode: 1"));
        assert!(block.contains("failedPaths: a.rs"));
    }

    #[test]
    fn byte_identical_across_two_builds() {
        let report = sample_report(
            vec![
                sample_result("cargo fmt --all -- --check", 0),
                sample_result("cargo nextest run --lib", 0),
            ],
            None,
        );
        let a = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        )
        .to_json_string()
        .unwrap();
        let b = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        )
        .to_json_string()
        .unwrap();
        assert_eq!(a, b);
        let parsed: VerifyCliJson = serde_json::from_str(&a).unwrap();
        assert_eq!(parsed.schema_version, 1);
        assert!(parsed.ok);
    }

    #[test]
    fn a_step_that_wrote_to_both_streams_has_both_in_failure_detail() {
        let mut result = sample_result("node --test", 1);
        result.stdout_summary = "499 !== 0\n".into();
        result.stderr_summary = "(node) warning: x\n".into();
        let report = sample_report(vec![result], None);
        let payload = VerifyCliJson::from_report(
            &report,
            VerifyScope::Full,
            None,
            fixture_assurance(&report),
        );
        let text = payload.to_json_string().unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["steps"][0]["failureDetail"],
            "stderr:\n(node) warning: x\nstdout:\n499 !== 0"
        );
    }

    #[test]
    fn step_status_from_exit_code_matrix() {
        assert_eq!(step_status_from_exit_code(0), "pass");
        assert_eq!(step_status_from_exit_code(1), "fail");
        assert_eq!(step_status_from_exit_code(3), "fail");
    }

    #[test]
    fn ok_matches_sig_exit_matrix_for_gate() {
        // Process exit 0 ↔ ok true; non-zero validation rejection ↔ ok false.
        for (exit, expect_ok) in [(0, true), (1, false), (3, false)] {
            let results = if exit == 0 {
                vec![sample_result("cargo test", 0)]
            } else {
                vec![sample_result("cargo test", exit)]
            };
            let report = sample_report(results, None);
            let payload = VerifyCliJson::from_report(
                &report,
                VerifyScope::Full,
                None,
                fixture_assurance(&report),
            );
            assert_eq!(payload.ok, expect_ok, "exit={exit}");
            assert_eq!(payload.ok, exit == 0);
        }
    }

    #[test]
    fn legacy_payload_without_execution_assurance_deserializes_none() {
        let legacy = r#"{
            "schemaVersion": 1,
            "ok": true,
            "scopeRequested": "fast",
            "scopeExecuted": "fast",
            "steps": [],
            "timestamp": "2026-07-28T12:00:00+00:00"
        }"#;
        let parsed: VerifyCliJson = serde_json::from_str(legacy).unwrap();
        assert!(parsed.execution_assurance.is_none());
        let round = serde_json::to_string(&parsed).unwrap();
        assert!(!round.contains("executionAssurance"));
        let report = sample_report(vec![sample_result("cargo fmt --all -- --check", 0)], None);
        let produced = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        let wire = produced.to_json_string().unwrap();
        assert!(wire.contains("\"testCasesRun\":null") || wire.contains("\"testCasesRun\": null"));
        let again: VerifyCliJson = serde_json::from_str(&wire).unwrap();
        assert!(again.execution_assurance.unwrap().test_cases_run.is_none());
    }

    fn sample_selection_evidence() -> crate::verify::selection_evidence::SelectionEvidenceJson {
        use crate::verify::plan::VerificationStep;
        use crate::verify::selection_evidence::{
            PredictionState, SelectionEvidenceInputs, build_selection_evidence,
        };
        let step = |command: &str| VerificationStep {
            command: command.to_string(),
            timeout_secs: 60,
            description: "step".into(),
            shell: false,
            budget_source: None,
        };
        let scoped = "cargo nextest run --workspace --all-features -E 'test(cli_scan)'";
        let steps = vec![step("cargo fmt --all -- --check"), step(scoped)];
        let results = vec![
            sample_result("cargo fmt --all -- --check", 0),
            sample_result(scoped, 1),
        ];
        build_selection_evidence(SelectionEvidenceInputs {
            planned_steps: &steps,
            results: &results,
            plan_source: Some(PlanSource::AutoPolicy),
            manual_requested: false,
            preview: false,
            refused: false,
            scope_requested: VerifyScope::Fast,
            fallback_reason: None,
            prediction_state: PredictionState::Ran,
            warning_count: 1,
            impact_freshness: None,
        })
    }

    #[test]
    fn selection_evidence_additive_schema_v1_legacy_deserializes_none() {
        let legacy = r#"{
            "schemaVersion": 1,
            "ok": true,
            "scopeRequested": "fast",
            "scopeExecuted": "fast",
            "steps": [],
            "timestamp": "2026-07-28T12:00:00+00:00"
        }"#;
        let parsed: VerifyCliJson = serde_json::from_str(legacy).unwrap();
        assert!(parsed.selection_evidence.is_none());
        let round = serde_json::to_string(&parsed).unwrap();
        assert!(!round.contains("selectionEvidence"));

        // from_report never sets it; the builder method does, and the root
        // schemaVersion stays at the shipped value.
        let report = sample_report(vec![sample_result("cargo fmt --all -- --check", 0)], None);
        let bare = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert!(bare.selection_evidence.is_none());
        assert!(!bare.to_json_string().unwrap().contains("selectionEvidence"));
        let with = bare.with_selection_evidence(sample_selection_evidence());
        assert_eq!(with.schema_version, VERIFY_JSON_SCHEMA_VERSION);
        assert_eq!(with.schema_version, 1);
        let wire = with.to_json_string().unwrap();
        let again: VerifyCliJson = serde_json::from_str(&wire).unwrap();
        assert_eq!(again.selection_evidence, with.selection_evidence);
        assert!(again.execution_assurance.is_some());
    }

    #[test]
    fn selection_evidence_serialization_is_deterministic_and_camel_case() {
        let report = sample_report(vec![sample_result("cargo fmt --all -- --check", 0)], None);
        let build = || {
            VerifyCliJson::from_report(&report, VerifyScope::Fast, None, fixture_assurance(&report))
                .with_selection_evidence(sample_selection_evidence())
                .to_json_string()
                .unwrap()
        };
        let a = build();
        assert_eq!(a, build(), "byte-identical across two builds");
        let value: serde_json::Value = serde_json::from_str(&a).unwrap();
        assert_eq!(value["schemaVersion"], 1);
        let packet = &value["selectionEvidence"];
        assert_eq!(packet["schemaVersion"], 1);
        assert_eq!(packet["basis"], "scoped-selection");
        assert_eq!(packet["prediction"]["state"], "ran");
        assert_eq!(packet["prediction"]["warningCount"], 1);
        assert!(packet["prediction"].get("impactFreshness").is_none());
        assert_eq!(packet["steps"][0]["state"], "passed");
        assert_eq!(packet["steps"][0]["kind"], "non-test");
        assert_eq!(packet["steps"][1]["kind"], "test-run");
        assert_eq!(packet["steps"][1]["state"], "failed");
        assert_eq!(packet["steps"][1]["exitCode"], 1);
        assert!(packet["steps"][0].get("exitCode").is_none());
        assert!(
            packet["limitationCodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "selection-soundness-not-established")
        );
        assert!(packet["omissions"].is_array());
        // The existing sibling packet is untouched and distinct.
        assert!(value.get("executionAssurance").is_some());
    }

    #[test]
    fn fast_check_is_absent_without_the_builder_and_additive_with_it() {
        let report = sample_report(vec![sample_result("cargo fmt --all -- --check", 0)], None);
        let bare = VerifyCliJson::from_report(
            &report,
            VerifyScope::Fast,
            None,
            fixture_assurance(&report),
        );
        assert!(bare.fast_check.is_none());
        let absent = bare.to_json_string().unwrap();
        assert!(!absent.contains("fastCheck"), "{absent}");
        let legacy: VerifyCliJson = serde_json::from_str(&absent).unwrap();
        assert!(legacy.fast_check.is_none());

        let fast: FastCheckJson = serde_json::from_str(
            r#"{"language":"go","coverage":"checks","state":"ran","checkCount":1}"#,
        )
        .unwrap();
        let present = bare.with_fast_check(fast).to_json_string().unwrap();
        let value: serde_json::Value = serde_json::from_str(&present).unwrap();
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["ok"], true);
        assert_eq!(value["fastCheck"]["language"], "go");
        assert_eq!(value["fastCheck"]["checkCount"], 1);
        assert!(value["fastCheck"].get("reason").is_none());
        assert!(value["fastCheck"].get("checksRan").is_none());
    }
}
