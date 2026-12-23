use crate::git::repo::{get_head_info, open_repo};
use crate::git::status::get_repo_status;
use crate::state::StateError;
use crate::state::layout::Layout;
use chrono::Utc;
use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

use super::plan::VerificationPlan;
use super::run_coverage::RunCoverage;

pub const LATEST_VERIFY_REPORT: &str = "latest-verify.json";
pub const VERIFY_HISTORY: &str = "verify-history.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerificationResult {
    pub command: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub stdout_summary: String,
    pub stderr_summary: String,
    pub truncated: bool,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerificationReport {
    pub plan: Option<VerificationPlan>,
    pub results: Vec<VerificationResult>,
    #[serde(default)]
    pub prediction_warnings: Vec<String>,
    #[serde(default)]
    pub suggested_actions: Vec<crate::verify::suggestions::Suggestion>,
    pub overall_pass: bool,
    pub timestamp: String,
    #[serde(default)]
    pub tx_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_checks: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<RunCoverage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyHistoryRecord {
    pub timestamp: String,
    pub passed: bool,
    pub duration_secs: u64,
    #[serde(default)]
    pub tx_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_checks: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "coverage_or_not_recorded"
    )]
    pub coverage: Option<RunCoverage>,
}

/// A `coverage` of another shape reads as not recorded, so that one row cannot
/// make the whole history unreadable.
fn coverage_or_not_recorded<'de, D>(deserializer: D) -> Result<Option<RunCoverage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    // An array would otherwise be read field by field.
    Ok(value
        .is_object()
        .then(|| serde_json::from_value(value).ok())
        .flatten())
}

impl VerificationReport {
    pub fn new(plan: Option<VerificationPlan>, results: Vec<VerificationResult>) -> Self {
        let overall_pass = results.iter().all(|result| result.exit_code == 0);
        Self {
            plan,
            results,
            prediction_warnings: Vec::new(),
            suggested_actions: Vec::new(),
            overall_pass,
            timestamp: Utc::now().to_rfc3339(),
            tx_id: None,
            no_checks: None,
            coverage: None,
        }
    }

    pub fn with_tx_id(mut self, tx_id: Option<String>) -> Self {
        self.tx_id = tx_id;
        self
    }

    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.prediction_warnings = warnings;
        self
    }

    pub fn with_suggested_actions(
        mut self,
        suggestions: Vec<crate::verify::suggestions::Suggestion>,
    ) -> Self {
        self.suggested_actions = suggestions;
        self
    }
}

pub fn write_verify_report(layout: &Layout, report: &VerificationReport) -> Result<()> {
    layout.ensure_state_dir()?;
    let report_path = layout.reports_dir().join(LATEST_VERIFY_REPORT);
    let json = serde_json::to_string_pretty(report)
        .map_err(std::io::Error::other)
        .map_err(|e| StateError::WriteReportFailed {
            path: report_path.to_string(),
            source: e,
        })?;

    fs::write(&report_path, json).map_err(|e| StateError::WriteReportFailed {
        path: report_path.to_string(),
        source: e,
    })?;

    // Update history
    update_verify_history(layout, report)?;

    Ok(())
}

/// Decode on-disk `VERIFY_HISTORY` JSON. Parse failure is an error — callers
/// must not treat it as an empty list (that looks like "none" and invites a wipe).
pub fn parse_verify_history(content: &str) -> Result<Vec<VerifyHistoryRecord>, serde_json::Error> {
    serde_json::from_str(content)
}

fn update_verify_history(layout: &Layout, report: &VerificationReport) -> Result<()> {
    let history_path = layout.reports_dir().join(VERIFY_HISTORY);
    // Old rows are kept as JSON values, so that what this version cannot read is
    // written back unchanged.
    let mut history: Vec<serde_json::Value> = if history_path.exists() {
        let content = fs::read_to_string(&history_path).into_diagnostic()?;
        match parse_verify_history(&content).and_then(|_| serde_json::from_str(&content)) {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    path = %history_path,
                    "failed to parse verify history JSON; skipping update to avoid wiping the file"
                );
                return Ok(());
            }
        }
    } else {
        Vec::new()
    };

    let total_duration_ms: u64 = report.results.iter().map(|r| r.duration_ms).sum();
    let record = VerifyHistoryRecord {
        timestamp: report.timestamp.clone(),
        passed: report.overall_pass,
        duration_secs: total_duration_ms / 1000,
        tx_id: report.tx_id.clone(),
        head: resolve_verify_history_head(layout),
        no_checks: report.no_checks.clone(),
        coverage: report.coverage.clone(),
    };
    history.push(serde_json::to_value(record).into_diagnostic()?);

    if history.len() > 100 {
        history.remove(0);
    }

    let json = serde_json::to_string_pretty(&history).into_diagnostic()?;
    fs::write(history_path, json).into_diagnostic()?;

    Ok(())
}

/// Bind only a porcelain-clean worktree HEAD. Omit when dirty, not a git
/// repo, or HEAD is unresolvable so a dirty/pre-commit verify cannot look
/// like proof of the last commit.
fn resolve_verify_history_head(layout: &Layout) -> Option<String> {
    let root = layout.root.as_std_path();
    let repo = open_repo(root).ok()?;
    let changes = get_repo_status(&repo).ok()?;
    if product_tree_dirty(layout, &changes) {
        return None;
    }
    let (hash, _) = get_head_info(&repo).ok()?;
    hash.filter(|h| !h.is_empty())
        .map(|h| h.to_ascii_lowercase())
}

fn product_tree_dirty(layout: &Layout, changes: &[crate::git::FileChange]) -> bool {
    changes
        .iter()
        .any(|change| !path_is_state_dir(layout, &change.path))
}

fn path_is_state_dir(layout: &Layout, path: &Path) -> bool {
    let state = layout.state_dir.as_std_path();
    path.starts_with(state)
        || path
            .components()
            .any(|c| c.as_os_str() == crate::state::layout::STATE_DIR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;
    use tempfile::tempdir;

    #[test]
    fn test_write_verify_report() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        let report = VerificationReport::new(
            None,
            vec![VerificationResult {
                command: "cargo test".to_string(),
                exit_code: 0,
                duration_ms: 123,
                stdout_summary: "ok".to_string(),
                stderr_summary: String::new(),
                truncated: false,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
            }],
        );

        write_verify_report(&layout, &report).unwrap();
        let saved = fs::read_to_string(layout.reports_dir().join(LATEST_VERIFY_REPORT)).unwrap();
        let loaded: VerificationReport = serde_json::from_str(&saved).unwrap();
        assert!(loaded.overall_pass);
        assert_eq!(loaded.results[0].command, "cargo test");
    }

    #[test]
    fn verify_history_corrupt_parse_does_not_wipe_file() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();
        let history_path = layout.reports_dir().join(VERIFY_HISTORY);
        let corrupt = "{not-valid-verify-history";
        fs::write(&history_path, corrupt).unwrap();

        let report = VerificationReport::new(
            None,
            vec![VerificationResult {
                command: "cargo test".to_string(),
                exit_code: 0,
                duration_ms: 1,
                stdout_summary: "ok".to_string(),
                stderr_summary: String::new(),
                truncated: false,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
            }],
        );

        write_verify_report(&layout, &report).unwrap();

        let after = fs::read_to_string(&history_path).unwrap();
        assert_eq!(
            after, corrupt,
            "corrupt verify-history.json must not be replaced with []+new row"
        );
    }

    fn sample_report() -> VerificationReport {
        VerificationReport::new(
            None,
            vec![VerificationResult {
                command: "cargo test".to_string(),
                exit_code: 0,
                duration_ms: 40,
                stdout_summary: "ok".to_string(),
                stderr_summary: String::new(),
                truncated: false,
                timestamp: "2026-09-11T00:00:00Z".to_string(),
            }],
        )
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("git")
    }

    fn init_clean_git(dir: &std::path::Path) {
        assert!(git(dir, &["init", "-b", "main"]).status.success());
        git(dir, &["config", "user.email", "t@example.com"]);
        git(dir, &["config", "user.name", "t"]);
        fs::write(dir.join("README.md"), "one\n").unwrap();
        assert!(git(dir, &["add", "README.md"]).status.success());
        assert!(git(dir, &["commit", "-m", "first"]).status.success());
    }

    #[test]
    fn verify_history_write_includes_head_when_resolvable() {
        let tmp = tempdir().unwrap();
        init_clean_git(tmp.path());
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        let old = r#"[{"timestamp":"2026-01-01T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"old"}]"#;
        layout.ensure_state_dir().unwrap();
        fs::write(layout.reports_dir().join(VERIFY_HISTORY), old).unwrap();
        let parsed = parse_verify_history(old).expect("old row without head still parses");
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].head.is_none());

        write_verify_report(&layout, &sample_report()).unwrap();
        let after = fs::read_to_string(layout.reports_dir().join(VERIFY_HISTORY)).unwrap();
        let recs = parse_verify_history(&after).expect("history");
        let newest = recs.last().expect("new row");
        let head = newest.head.as_deref().expect("clean repo writes head");
        assert_eq!(head.len(), 40, "{head}");
        assert!(
            head.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "{head}"
        );
        let expected = String::from_utf8_lossy(&git(tmp.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_ascii_lowercase();
        assert_eq!(head, expected);
    }

    #[test]
    fn verify_history_write_omits_head_when_dirty() {
        let tmp = tempdir().unwrap();
        init_clean_git(tmp.path());
        fs::write(tmp.path().join("dirty.rs"), "fn x() {}\n").unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        write_verify_report(&layout, &sample_report()).unwrap();
        let after = fs::read_to_string(layout.reports_dir().join(VERIFY_HISTORY)).unwrap();
        let recs = parse_verify_history(&after).expect("history");
        assert_eq!(recs.len(), 1);
        assert!(recs[0].head.is_none(), "{after}");
    }

    #[test]
    fn unmarked_report_serializes_the_existing_key_set() {
        let value = serde_json::to_value(sample_report()).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "overallPass",
                "plan",
                "predictionWarnings",
                "results",
                "suggestedActions",
                "timestamp",
                "txId",
            ]
        );
    }

    #[test]
    fn report_no_checks_serializes_only_when_some() {
        let mut marked = sample_report();
        marked.no_checks = Some("no-examined-changes".to_string());
        let value = serde_json::to_value(&marked).unwrap();
        assert_eq!(
            value.get("noChecks").and_then(|v| v.as_str()),
            Some("no-examined-changes")
        );
        let unmarked = serde_json::to_value(sample_report()).unwrap();
        assert!(unmarked.get("noChecks").is_none());
        let text = serde_json::to_string(&sample_report()).unwrap();
        let parsed: VerificationReport = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.no_checks, None);
    }

    #[test]
    fn history_record_no_checks_serializes_only_when_some() {
        let marked = VerifyHistoryRecord {
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            passed: true,
            duration_secs: 1,
            tx_id: None,
            head: None,
            no_checks: Some("documents-only".to_string()),
            coverage: None,
        };
        let value = serde_json::to_value(&marked).unwrap();
        assert_eq!(
            value.get("no_checks").and_then(|v| v.as_str()),
            Some("documents-only")
        );
        assert!(value.get("noChecks").is_none());
        let unmarked = VerifyHistoryRecord {
            no_checks: None,
            ..marked
        };
        let value = serde_json::to_value(&unmarked).unwrap();
        assert!(value.get("no_checks").is_none());
        let parsed: VerifyHistoryRecord = serde_json::from_str(
            r#"{"timestamp":"2026-01-01T00:00:00Z","passed":true,"duration_secs":1}"#,
        )
        .unwrap();
        assert_eq!(parsed.no_checks, None);
    }

    #[test]
    fn history_row_without_coverage_stays_unknown_and_is_written_back_unchanged() {
        let old =
            r#"{"timestamp":"2026-01-01T00:00:00Z","passed":true,"duration_secs":1,"tx_id":"old"}"#;
        let parsed: VerifyHistoryRecord = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.coverage, None);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            serde_json::from_str::<serde_json::Value>(old).unwrap()
        );
    }

    #[test]
    fn coverage_of_another_shape_reads_as_not_recorded_and_is_written_back() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();
        let history_path = layout.reports_dir().join(VERIFY_HISTORY);
        let shapes = [
            serde_json::json!(5),
            serde_json::json!({"level": "all"}),
            serde_json::json!(["full"]),
            serde_json::json!({"scope": "later"}),
        ];
        let rows: Vec<serde_json::Value> = shapes
            .iter()
            .map(|coverage| {
                serde_json::json!({
                    "timestamp": "2026-01-01T00:00:00Z",
                    "passed": true,
                    "duration_secs": 1,
                    "coverage": coverage,
                })
            })
            .collect();
        let old = serde_json::to_string(&rows).unwrap();
        fs::write(&history_path, &old).unwrap();

        let parsed = parse_verify_history(&old).expect("history");
        assert!(parsed[..3].iter().all(|row| row.coverage.is_none()));
        assert!(parsed[3].coverage.is_some());

        write_verify_report(&layout, &sample_report()).unwrap();

        let after: Vec<serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
        assert_eq!(after.len(), rows.len() + 1);
        assert_eq!(after[..rows.len()], rows[..]);
    }

    #[test]
    fn coverage_is_copied_into_the_report_and_the_history_row() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        let coverage = RunCoverage::for_run(
            false,
            false,
            crate::verify::plan::VerifyScope::Fast,
            Some(("main", "abc")),
        );
        let mut report = sample_report();
        report.coverage = Some(coverage.clone());

        write_verify_report(&layout, &report).unwrap();

        let saved = fs::read_to_string(layout.reports_dir().join(LATEST_VERIFY_REPORT)).unwrap();
        let loaded: VerificationReport = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.coverage.as_ref(), Some(&coverage));
        let history = fs::read_to_string(layout.reports_dir().join(VERIFY_HISTORY)).unwrap();
        let rows = parse_verify_history(&history).unwrap();
        assert_eq!(rows[0].coverage.as_ref(), Some(&coverage));
    }
}
