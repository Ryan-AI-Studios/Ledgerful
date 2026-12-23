//! 0699: the "no checks ran" marker stored with a fast verification run.
//! 0722: the stored plan also says what the run covered.

use crate::verify::results::VerificationReport;

pub(crate) const NO_CHECKS_KEY: &str = "noChecks";

impl VerificationReport {
    pub(crate) fn plan_json_for_storage(&self) -> Option<String> {
        let plan = self.plan.as_ref()?;
        if self.no_checks.is_none() && self.coverage.is_none() {
            return serde_json::to_string(plan).ok();
        }
        let mut value = serde_json::to_value(plan).ok()?;
        let object = value.as_object_mut()?;
        if let Some(reason) = &self.no_checks {
            object.insert(
                NO_CHECKS_KEY.to_string(),
                serde_json::Value::String(reason.clone()),
            );
        }
        if let Some(coverage) = &self.coverage {
            object.insert("coverage".to_string(), serde_json::to_value(coverage).ok()?);
        }
        serde_json::to_string(&value).ok()
    }
}

pub(crate) fn marker_from_plan_json(text: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(text).ok()?;
    value.get(NO_CHECKS_KEY)?.as_str().map(str::to_owned)
}

pub(crate) fn marker_for_run(
    requested: Option<&str>,
    result_count: usize,
    overall_success: bool,
) -> Option<String> {
    if result_count == 0 && overall_success {
        requested.map(str::to_owned)
    } else {
        None
    }
}

/// Fixed display labels for a stored no-check reason. Arbitrary stored text is
/// never echoed; unknown or empty values collapse to `unknown`.
pub(crate) fn reason_label(reason: &str) -> &'static str {
    match reason {
        "no-examined-changes" => "no-examined-changes",
        "no-changes-since-base" => "no-changes-since-base",
        "documents-only" => "documents-only",
        "ignored-paths-only" => "ignored-paths-only",
        "git-unavailable" => "git-unavailable",
        "no-steps-planned" => "no-steps-planned",
        _ => "unknown",
    }
}

#[cfg(feature = "web")]
pub(crate) fn health_message(reason: &str) -> String {
    match reason {
        "no-examined-changes" => "The latest verification run ran no checks: the fast check found no uncommitted changes that it examines. Committed changes are not checked.".to_string(),
        "no-changes-since-base" => "The latest verification run ran no checks: the fast check found no changes since the base that it examines.".to_string(),
        "documents-only" => "The latest verification run ran no checks: the changes the fast check examines are documents or images. It has no check for them.".to_string(),
        "ignored-paths-only" => "The latest verification run ran no checks: the changed files the fast check found are all in locations it does not examine (the watch ignore list or an exempt directory).".to_string(),
        "git-unavailable" => "The latest verification run ran no checks: this directory is not a git repository, or git could not open it, so no changed files were examined.".to_string(),
        "no-steps-planned" => "The latest verification run ran no checks: the fast check planned no steps for these changes.".to_string(),
        _ => "The latest verification run ran no checks.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::plan::{PlanSource, VerificationPlan, VerificationStep};

    fn one_step_plan() -> VerificationPlan {
        VerificationPlan {
            source: Some(PlanSource::AutoPolicy),
            steps: vec![VerificationStep {
                command: "python -m pytest".to_string(),
                timeout_secs: 60,
                description: "pytest".to_string(),
                shell: false,
                budget_source: None,
            }],
            fallback_reason: None,
            refused: false,
        }
    }

    #[test]
    fn marked_plan_json_parses_back_into_an_equal_plan() {
        let plan = one_step_plan();
        let mut report = VerificationReport::new(Some(plan.clone()), vec![]);
        report.no_checks = Some("documents-only".to_string());
        let text = report.plan_json_for_storage().expect("plan json");
        let parsed: VerificationPlan = serde_json::from_str(&text).expect("plan");
        assert_eq!(parsed, plan);
        let value: serde_json::Value = serde_json::from_str(&text).expect("value");
        assert_eq!(
            value.get("noChecks").and_then(|v| v.as_str()),
            Some("documents-only")
        );
    }

    #[test]
    fn plan_json_for_storage_without_a_marker_is_the_plain_serialization() {
        let plan = one_step_plan();
        let report = VerificationReport::new(Some(plan.clone()), vec![]);
        let text = report.plan_json_for_storage().expect("plan json");
        assert_eq!(text, serde_json::to_string(&plan).expect("plain"));
        assert!(!text.contains("noChecks"));
    }

    #[test]
    fn plan_json_for_storage_carries_the_coverage_of_the_report() {
        let plan = one_step_plan();
        let mut report = VerificationReport::new(Some(plan.clone()), vec![]);
        report.coverage = Some(crate::verify::run_coverage::RunCoverage::for_run(
            false,
            false,
            crate::verify::plan::VerifyScope::Fast,
            None,
        ));
        let text = report.plan_json_for_storage().expect("plan json");
        let parsed: VerificationPlan = serde_json::from_str(&text).expect("plan");
        assert_eq!(parsed, plan);
        let value: serde_json::Value = serde_json::from_str(&text).expect("value");
        assert_eq!(value["coverage"], serde_json::json!({"scope":"fast"}));
        assert!(value.get("noChecks").is_none());
    }

    #[test]
    fn marker_from_plan_json_is_total() {
        assert_eq!(marker_from_plan_json("not json"), None);
        assert_eq!(marker_from_plan_json(""), None);
        assert_eq!(marker_from_plan_json("[]"), None);
        assert_eq!(marker_from_plan_json("\"x\""), None);
        assert_eq!(marker_from_plan_json("{\"noChecks\":5}"), None);
        assert_eq!(marker_from_plan_json("{\"steps\":[]}"), None);
        assert_eq!(
            marker_from_plan_json("{\"steps\":[],\"noChecks\":\"documents-only\"}"),
            Some("documents-only".to_string())
        );
    }

    #[test]
    fn marker_for_run_requires_zero_results_and_success() {
        assert_eq!(
            marker_for_run(Some("no-examined-changes"), 0, true),
            Some("no-examined-changes".to_string())
        );
        assert_eq!(marker_for_run(Some("no-examined-changes"), 1, true), None);
        assert_eq!(marker_for_run(Some("no-examined-changes"), 0, false), None);
        assert_eq!(marker_for_run(None, 0, true), None);
    }

    #[test]
    fn reason_label_keeps_the_six_known_reasons_and_hides_unknown_text() {
        for label in [
            "no-examined-changes",
            "no-changes-since-base",
            "documents-only",
            "ignored-paths-only",
            "git-unavailable",
            "no-steps-planned",
        ] {
            assert_eq!(reason_label(label), label);
        }
        assert_eq!(reason_label(""), "unknown");
        assert_eq!(reason_label("something-else"), "unknown");
        assert_eq!(reason_label("SECRET raw log text"), "unknown");
    }

    #[cfg(feature = "web")]
    #[test]
    fn health_message_never_reads_as_a_pass_or_a_stale_run() {
        let labels = [
            "no-examined-changes",
            "documents-only",
            "ignored-paths-only",
            "git-unavailable",
            "no-steps-planned",
            "something-else",
        ];
        for label in labels {
            let message = health_message(label).to_lowercase();
            for forbidden in ["stale", "older than", "passed", "healthy"] {
                assert!(
                    !message.contains(forbidden),
                    "{label} message contains {forbidden}: {message}"
                );
            }
        }
    }
}
