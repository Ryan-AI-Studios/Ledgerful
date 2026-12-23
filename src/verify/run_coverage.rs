//! 0722: what a saved verification run covered.

use serde::{Deserialize, Serialize};

use crate::verify::plan::VerifyScope;

/// A run saved by an older version has no value. Readers show that as unknown.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum CoverageScope {
    Fast,
    Full,
    Configured,
    Command,
    /// Written by a later version. `other` must stay on the last variant.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunCoverage {
    pub scope: CoverageScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
}

impl RunCoverage {
    /// `manual`: a command given to `verify`. `base` is the `--base-ref` name and merge base.
    ///
    /// A fast request stays `fast` when it fell back to the whole test suite:
    /// that plan can leave out the doc tests and the slow tier of a full run.
    pub(crate) fn for_run(
        manual: bool,
        configured: bool,
        requested: VerifyScope,
        base: Option<(&str, &str)>,
    ) -> Self {
        let scope = if manual {
            CoverageScope::Command
        } else if configured {
            CoverageScope::Configured
        } else if requested.is_fast() {
            CoverageScope::Fast
        } else {
            CoverageScope::Full
        };
        let base = base.filter(|_| scope == CoverageScope::Fast);
        Self {
            scope,
            base_ref: base.map(|(base_ref, _)| base_ref.to_string()),
            base_commit: base.map(|(_, commit)| commit.to_string()),
        }
    }
}

/// The words the text reports use for a saved run.
pub(crate) fn coverage_label(coverage: Option<&RunCoverage>) -> String {
    let Some(coverage) = coverage else {
        return "scope not recorded".to_string();
    };
    let mut label = match coverage.scope {
        CoverageScope::Unknown => return "scope not recorded".to_string(),
        CoverageScope::Fast => "quick check",
        CoverageScope::Full => "full run",
        CoverageScope::Configured => "configured steps",
        CoverageScope::Command => "own command",
    }
    .to_string();
    // Stored text comes from a local file: keep control characters off the terminal.
    let printable = |text: &str| -> String { text.chars().filter(|c| !c.is_control()).collect() };
    if let Some(base_ref) = &coverage.base_ref {
        label.push_str(&format!(" since {}", printable(base_ref)));
        if let Some(commit) = &coverage.base_commit {
            let short: String = printable(commit).chars().take(7).collect();
            label.push_str(&format!(" ({short})"));
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "1a2b3c4d5e6f";

    #[test]
    fn scope_for_each_kind_of_run() {
        let base = Some(("main", COMMIT));
        let cases = [
            (false, false, VerifyScope::Fast, CoverageScope::Fast),
            (false, false, VerifyScope::Full, CoverageScope::Full),
            (false, true, VerifyScope::Fast, CoverageScope::Configured),
            (false, true, VerifyScope::Full, CoverageScope::Configured),
            (true, false, VerifyScope::Full, CoverageScope::Command),
            (true, true, VerifyScope::Fast, CoverageScope::Command),
        ];
        for (manual, configured, requested, expected) in cases {
            let coverage = RunCoverage::for_run(manual, configured, requested, None);
            assert_eq!(coverage.scope, expected);
            assert_eq!(coverage.base_ref, None);
            assert_eq!(coverage.base_commit, None);
        }
        let fast = RunCoverage::for_run(false, false, VerifyScope::Fast, base);
        assert_eq!(fast.base_ref.as_deref(), Some("main"));
        assert_eq!(fast.base_commit.as_deref(), Some(COMMIT));
        let configured = RunCoverage::for_run(false, true, VerifyScope::Fast, base);
        assert_eq!(configured.base_ref, None);
        assert_eq!(configured.base_commit, None);
    }

    #[test]
    fn json_is_camel_case_and_omits_an_absent_base() {
        let with_base =
            RunCoverage::for_run(false, false, VerifyScope::Fast, Some(("main", COMMIT)));
        assert_eq!(
            serde_json::to_value(&with_base).expect("json"),
            serde_json::json!({"scope":"fast","baseRef":"main","baseCommit":COMMIT})
        );
        let command = RunCoverage::for_run(true, false, VerifyScope::Full, None);
        assert_eq!(
            serde_json::to_value(&command).expect("json"),
            serde_json::json!({"scope":"command"})
        );
    }

    #[test]
    fn a_scope_from_a_later_version_keeps_the_history_readable() {
        let rows = crate::verify::results::parse_verify_history(
            r#"[
                {"timestamp":"2026-01-01T00:00:00Z","passed":true,"duration_secs":1,"coverage":{"scope":"fast"}},
                {"timestamp":"2026-01-02T00:00:00Z","passed":true,"duration_secs":1,"coverage":{"scope":"later","baseRef":"main","baseCommit":"1a2b3c4d"}},
                {"timestamp":"2026-01-03T00:00:00Z","passed":true,"duration_secs":1,"coverage":{"scope":"full"}}
            ]"#,
        )
        .expect("history");
        let scopes: Vec<Option<CoverageScope>> = rows
            .iter()
            .map(|row| row.coverage.as_ref().map(|coverage| coverage.scope))
            .collect();
        assert_eq!(
            scopes,
            [
                Some(CoverageScope::Fast),
                Some(CoverageScope::Unknown),
                Some(CoverageScope::Full)
            ]
        );
        assert_eq!(
            coverage_label(rows[1].coverage.as_ref()),
            "scope not recorded"
        );
    }

    #[test]
    fn labels_never_read_an_unknown_or_quick_run_as_full() {
        assert_eq!(coverage_label(None), "scope not recorded");
        let fast = RunCoverage::for_run(
            false,
            false,
            VerifyScope::Fast,
            Some(("ma\u{1b}in", COMMIT)),
        );
        assert_eq!(
            coverage_label(Some(&fast)),
            "quick check since main (1a2b3c4)"
        );
        let full = RunCoverage::for_run(false, false, VerifyScope::Full, None);
        assert_eq!(coverage_label(Some(&full)), "full run");
        let configured = RunCoverage::for_run(false, true, VerifyScope::Full, None);
        assert_eq!(coverage_label(Some(&configured)), "configured steps");
        let command = RunCoverage::for_run(true, false, VerifyScope::Full, None);
        assert_eq!(coverage_label(Some(&command)), "own command");
    }
}
