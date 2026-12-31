//! Health-score computation for the project list endpoint.

use std::collections::BTreeSet;
use std::path::Path;

use crate::commands::session::classify_impact_cache;
use crate::git::repo::{get_head_info, open_repo};
use crate::git::status::{filter_ignored_for_layout, get_repo_status};
use crate::state::layout::Layout;
use crate::state::reports::{
    LATEST_IMPACT_REPORT, LATEST_SCAN_REPORT, LatestImpactReport, read_latest_impact_report,
    read_latest_scan_timestamp,
};

/// The penalty when the risk of what is in the tree is not known.
const UNKNOWN_RISK_PENALTY: i64 = 40;

/// Compute a health score from the working tree, the latest impact report and
/// doctor state. The score answers "is there something in this project now that
/// needs attention".
///
/// Formula: `100 - (risk_penalty) - (doctor_failures * 20)`, clamped to `[0, 100]`.
///
/// Inputs:
/// - `risk_penalty` (0..=60), decided by the working tree first. The tree is
///   read live, with the changes that the impact scan counts (staged, unstaged
///   and untracked; `watch.ignore_patterns` are left out):
///   - clean: 0, whatever the report says, also when there is none;
///   - changed, and the latest report was made for the current HEAD and
///     analyzed exactly the files that are changed now: the report's risk. A
///     further edit of those files does not show;
///   - changed, and there is no readable report, it was made for another HEAD
///     or other files, or it is the marker of a clean tree: 40, because the
///     risk is unknown;
///   - not readable (no git repository, or an error): the report's risk.
///
///   The report's risk is its top-level `riskLevel`: `"high" -> 60`,
///   `"medium" -> 30`, `"low" -> 5`, and 0 for a clean-tree tombstone. A
///   **missing or unparseable** report counts 40 (M8 opencode-review M1): an
///   unintelligible risk signal is not a clean bill of health. The only
///   available risk signal is this enum, because `changes[]` carries no
///   per-file risk.
/// - `doctor_failures`: `failures` field from the most recent
///   `doctor-results.json` (written by `execute_doctor`). As of 0109,
///   `failures = count(block) + count(warn WHERE category != optional)`.
///   Optional backends (embed/completion/SCIP/sccache/gemini) never
///   contribute. Returns 0 if the file is absent (`Err(NotFound)`); logs a
///   warning if present but unparseable.
///
/// The function reads only: it writes nothing and runs no scan.
///
/// It returns `(health_score, last_scan_at)`. A scan without impact analysis
/// has no risk assessment, so a scan report never changes the score.
/// `last_scan_at` is the later instant of (a) the `timestampUtc` of the impact
/// report or clean-tree tombstone and (b) the `timestampUtc` of
/// `latest-scan.json`, or `None` when neither is readable. On a tie, or when
/// the impact-side value does not parse, the impact-side value is returned
/// unchanged (see `pick_last_scan_at`).
pub(crate) fn compute_health_score(layout: &Layout) -> (u8, Option<String>) {
    let report = read_latest_impact_report(layout);
    let impact_scan_at = match &report {
        Ok(Some(LatestImpactReport::Packet(packet))) => Some(packet.timestamp_utc.clone()),
        Ok(Some(LatestImpactReport::CleanTree(tombstone))) => Some(tombstone.timestamp_utc.clone()),
        Ok(None) | Err(_) => None,
    };

    let risk_penalty = match read_tree_state(layout) {
        TreeState::Clean => 0,
        TreeState::Changed { head, files } => match &report {
            // The marker says that the tree was clean; it no longer is.
            Ok(Some(LatestImpactReport::CleanTree(_))) => UNKNOWN_RISK_PENALTY,
            Ok(Some(found))
                if !classify_impact_cache(Some(found), head.as_deref()).valid_for_head =>
            {
                UNKNOWN_RISK_PENALTY
            }
            Ok(Some(LatestImpactReport::Packet(packet)))
                if path_set(packet.changes.iter().map(|change| change.path.as_path())) != files =>
            {
                UNKNOWN_RISK_PENALTY
            }
            _ => report_risk_penalty(layout, &report),
        },
        TreeState::Unreadable => report_risk_penalty(layout, &report),
    };

    let doctor_failures = read_doctor_failures(layout);

    let raw = 100i64 - risk_penalty - (doctor_failures as i64 * 20);
    let score = raw.clamp(0, 100) as u8;
    let last_scan_at = pick_last_scan_at(impact_scan_at, scan_report_timestamp(layout));

    (score, last_scan_at)
}

/// The penalty that the report itself carries.
fn report_risk_penalty(
    layout: &Layout,
    report: &miette::Result<Option<LatestImpactReport>>,
) -> i64 {
    match report {
        Ok(Some(LatestImpactReport::Packet(packet))) => match packet.risk_level {
            crate::impact::packet::RiskLevel::High => 60,
            crate::impact::packet::RiskLevel::Medium => 30,
            crate::impact::packet::RiskLevel::Low => 5,
        },
        // A clean-tree tombstone is a known-good state, not an unknown report:
        // there is nothing risky to penalize for.
        Ok(Some(LatestImpactReport::CleanTree(_))) => 0,
        Ok(None) => {
            tracing::warn!(
                "No impact report at {}; applying 40-point missing-report penalty",
                layout.reports_dir().join(LATEST_IMPACT_REPORT)
            );
            UNKNOWN_RISK_PENALTY
        }
        Err(e) => {
            tracing::warn!(
                "Failed to read/deserialize impact report at {}: {}; \
                 applying 40-point unknown-report penalty",
                layout.reports_dir().join(LATEST_IMPACT_REPORT),
                e
            );
            UNKNOWN_RISK_PENALTY
        }
    }
}

/// What the working tree holds now, as far as the score needs it.
enum TreeState {
    Clean,
    Changed {
        head: Option<String>,
        files: BTreeSet<String>,
    },
    /// No git repository, or git cannot be read.
    Unreadable,
}

fn read_tree_state(layout: &Layout) -> TreeState {
    match try_read_tree_state(layout) {
        Ok(state) => state,
        Err(e) => {
            tracing::debug!("Health score cannot read the working tree: {}", e);
            TreeState::Unreadable
        }
    }
}

fn try_read_tree_state(layout: &Layout) -> miette::Result<TreeState> {
    let repo = open_repo(layout.root.as_std_path())?;
    let changes = filter_ignored_for_layout(layout, get_repo_status(&repo)?)?;
    if changes.is_empty() {
        return Ok(TreeState::Clean);
    }
    let (head, _) = get_head_info(&repo)?;
    let files = path_set(changes.iter().map(|change| change.path.as_path()));
    Ok(TreeState::Changed { head, files })
}

fn path_set<'a>(paths: impl Iterator<Item = &'a Path>) -> BTreeSet<String> {
    paths
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// The scan report's recorded time. A missing, legacy or unparseable stamp is
/// `None`; a read error is logged and also `None`, never an HTTP error.
fn scan_report_timestamp(layout: &Layout) -> Option<String> {
    match read_latest_scan_timestamp(layout) {
        Ok(stamp) => stamp,
        Err(e) => {
            tracing::warn!(
                "Failed to read scan report at {}: {}; ignoring its timestamp",
                layout.reports_dir().join(LATEST_SCAN_REPORT),
                e
            );
            None
        }
    }
}

/// The newer instant wins; the impact side (`primary`) wins ties and any case
/// where either value does not parse as RFC 3339. Parsed, not string-compared,
/// because offset spelling and fractional width differ (`Z`, `+00:00`, `+02:00`).
fn pick_last_scan_at(primary: Option<String>, scan: Option<String>) -> Option<String> {
    match (primary, scan) {
        (primary, None) => primary,
        (None, scan) => scan,
        (Some(primary), Some(scan)) => {
            let scan_is_newer = match (
                chrono::DateTime::parse_from_rfc3339(&primary),
                chrono::DateTime::parse_from_rfc3339(&scan),
            ) {
                (Ok(primary_at), Ok(scan_at)) => scan_at > primary_at,
                _ => false,
            };
            if scan_is_newer {
                Some(scan)
            } else {
                Some(primary)
            }
        }
    }
}

/// Read `doctor_failures` from the most recent `doctor-results.json`.
///
/// File schema (0109 + 0129 additive): `{ failures, timestamp, readyForPublish,
/// block, warn, info, findings? }`. **`failures`** uses the dashboard formula
/// (block + non-optional warn). Additive `findings` (agent top-N) is ignored
/// here — health still scores only `failures`. The legacy
/// `results: [{ passed: bool }]` array shape is still accepted on read. File
/// lives in `state_subdir()`; `NotFound` → 0; parse failure logs a warning.
fn read_doctor_failures(layout: &Layout) -> u64 {
    let path = layout.state_subdir().join("doctor-results.json");
    match std::fs::read_to_string(&path) {
        Ok(contents) => match serde_json::from_str::<serde_json::Value>(&contents) {
            Ok(json) => {
                if let Some(n) = json.get("failures").and_then(|v| v.as_u64()) {
                    return n;
                }
                if let Some(arr) = json.get("results").and_then(|v| v.as_array()) {
                    return arr
                        .iter()
                        .filter(|r| r.get("passed").and_then(|p| p.as_bool()) == Some(false))
                        .count() as u64;
                }
                tracing::warn!(
                    "doctor-results.json at {} has no `failures` or `results` field; \
                     defaulting to 0",
                    path
                );
                0
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to parse doctor-results.json at {}: {}; defaulting to 0",
                    path,
                    e
                );
                0
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => {
            tracing::warn!(
                "Failed to read doctor-results.json at {}: {}; defaulting to 0",
                path,
                e
            );
            0
        }
    }
}

/// Map a health score (0-100) to a project status string.
///
/// Thresholds (documented per `conductor/trackM8/spec.md:55`):
/// - `>= 80` -> `"healthy"`
/// - `>= 50` -> `"warning"`
/// - `<  50` -> `"critical"`
///
/// Rationale: a score of 100 is the "no signals" baseline; any
/// non-zero penalty moves the project out of "healthy". A score of
/// 50 is the half-way mark and signals the dashboard should warn the
/// user that the project is at risk. Anything below 50 is a critical
/// state.
pub(crate) fn project_status_from_score(score: u8) -> &'static str {
    if score >= 80 {
        "healthy"
    } else if score >= 50 {
        "warning"
    } else {
        "critical"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::{ChangedFile, ImpactPacket, RiskLevel};
    use crate::state::reports::write_impact_report;
    use camino::Utf8Path;
    use tempfile::{TempDir, tempdir};

    const AT_0900: &str = "2026-06-17T09:00:00Z";
    const AT_1100: &str = "2026-06-17T11:00:00Z";
    const AT_1200: &str = "2026-06-17T12:00:00Z";
    const LEGACY_SCAN_BODY: &str = r#"{"headHash":"abc123","branchName":"main","isClean":false,"changes":[],"diffSummaries":[]}"#;

    /// Temp layout with `reports_dir()` created, so hand-written JSON can be
    /// written straight into it. The `TempDir` must outlive the layout.
    fn fixture() -> (TempDir, Layout) {
        let tmp = tempdir().unwrap();
        let layout = Layout::new(Utf8Path::from_path(tmp.path()).unwrap());
        std::fs::create_dir_all(layout.reports_dir()).unwrap();
        (tmp, layout)
    }

    /// A low-risk impact packet (not a tombstone: `tree_clean` defaults to false).
    fn seed_impact(layout: &Layout, timestamp_utc: &str) {
        let packet = ImpactPacket {
            timestamp_utc: timestamp_utc.to_string(),
            risk_level: RiskLevel::Low,
            ..Default::default()
        };
        write_impact_report(layout, &packet).unwrap();
    }

    fn seed_tombstone(layout: &Layout, timestamp_utc: &str) {
        let body = format!(
            r#"{{"status":"clean_tree","headHash":"abc123","branchName":"main","schemaVersion":"v1","treeClean":true,"timestampUtc":"{timestamp_utc}","changes":[]}}"#
        );
        std::fs::write(layout.reports_dir().join(LATEST_IMPACT_REPORT), body).unwrap();
    }

    fn seed_corrupt_impact(layout: &Layout) {
        std::fs::write(
            layout.reports_dir().join(LATEST_IMPACT_REPORT),
            "{ this is not valid JSON",
        )
        .unwrap();
    }

    fn scan_body(timestamp_utc: &str) -> String {
        format!(
            r#"{{"headHash":"abc123","branchName":"main","isClean":false,"changes":[],"diffSummaries":[],"timestampUtc":"{timestamp_utc}"}}"#
        )
    }

    fn seed_scan(layout: &Layout, body: &str) {
        std::fs::write(layout.reports_dir().join(LATEST_SCAN_REPORT), body).unwrap();
    }

    #[test]
    fn pick_last_scan_at_table() {
        let cases = [
            // (primary, scan, expected)
            (None, None, None),
            (Some(AT_0900), None, Some(AT_0900)),
            (None, Some(AT_1200), Some(AT_1200)),
            // scan strictly later: scan wins
            (Some(AT_0900), Some(AT_1200), Some(AT_1200)),
            // scan earlier: primary wins
            (Some(AT_0900), Some("2026-06-17T08:00:00Z"), Some(AT_0900)),
            // 10:30+02:00 is 08:30Z: lexicographically larger, earlier as an instant
            (
                Some(AT_0900),
                Some("2026-06-17T10:30:00+02:00"),
                Some(AT_0900),
            ),
            // equal instants, different spelling: primary wins the tie
            (
                Some(AT_0900),
                Some("2026-06-17T09:00:00+00:00"),
                Some(AT_0900),
            ),
            // unparseable primary stays verbatim
            (Some("garbage"), Some(AT_1200), Some("garbage")),
            // 12:00+02:00 is 10:00Z: later than 09:00Z, scan wins
            (
                Some(AT_0900),
                Some("2026-06-17T12:00:00+02:00"),
                Some("2026-06-17T12:00:00+02:00"),
            ),
            // 08:30-02:00 is 10:30Z: lexicographically smaller, later as an instant
            (
                Some(AT_0900),
                Some("2026-06-17T08:30:00-02:00"),
                Some("2026-06-17T08:30:00-02:00"),
            ),
            // unparseable scan never wins
            (Some(AT_0900), Some("garbage"), Some(AT_0900)),
        ];
        for (primary, scan, expected) in cases {
            let got = pick_last_scan_at(primary.map(String::from), scan.map(String::from));
            assert_eq!(
                got.as_deref(),
                expected,
                "primary={primary:?} scan={scan:?}"
            );
        }
    }

    #[test]
    fn compute_health_score_no_reports_has_no_scan_time() {
        let (_tmp, layout) = fixture();
        // 100 - 40 (missing impact report) - 0 (no doctor file) = 60
        assert_eq!(compute_health_score(&layout), (60, None));
    }

    #[test]
    fn compute_health_score_scan_stamp_only_keeps_the_missing_report_penalty() {
        let (_tmp, layout) = fixture();
        seed_scan(&layout, &scan_body(AT_1200));
        // The scan supplies the time but is not a risk assessment: still 100 - 40.
        assert_eq!(
            compute_health_score(&layout),
            (60, Some(AT_1200.to_string()))
        );
    }

    #[test]
    fn compute_health_score_tombstone_only_uses_the_tombstone_time() {
        let (_tmp, layout) = fixture();
        seed_tombstone(&layout, AT_1100);
        // 100 - 0 (clean tree) = 100
        assert_eq!(
            compute_health_score(&layout),
            (100, Some(AT_1100.to_string()))
        );
    }

    #[test]
    fn compute_health_score_impact_only_uses_the_impact_time() {
        let (_tmp, layout) = fixture();
        seed_impact(&layout, AT_0900);
        // 100 - 5 (low) = 95
        assert_eq!(
            compute_health_score(&layout),
            (95, Some(AT_0900.to_string()))
        );
    }

    #[test]
    fn compute_health_score_newer_scan_stamp_replaces_impact_time_not_score() {
        let (_tmp, layout) = fixture();
        seed_impact(&layout, AT_0900);
        seed_scan(&layout, &scan_body(AT_1200));
        // score from impact (95), time from the later scan (12:00Z)
        assert_eq!(
            compute_health_score(&layout),
            (95, Some(AT_1200.to_string()))
        );
    }

    #[test]
    fn compute_health_score_newer_impact_time_beats_older_scan_stamp() {
        let (_tmp, layout) = fixture();
        seed_impact(&layout, AT_1200);
        seed_scan(&layout, &scan_body(AT_0900));
        assert_eq!(
            compute_health_score(&layout),
            (95, Some(AT_1200.to_string()))
        );
    }

    #[test]
    fn compute_health_score_newer_scan_stamp_replaces_tombstone_time() {
        let (_tmp, layout) = fixture();
        seed_tombstone(&layout, AT_1100);
        seed_scan(&layout, &scan_body(AT_1200));
        assert_eq!(
            compute_health_score(&layout),
            (100, Some(AT_1200.to_string()))
        );
    }

    #[test]
    fn compute_health_score_corrupt_scan_file_alone_has_no_scan_time() {
        let (_tmp, layout) = fixture();
        seed_scan(&layout, "{ this is not valid JSON");
        assert_eq!(compute_health_score(&layout), (60, None));
    }

    #[test]
    fn compute_health_score_corrupt_scan_file_keeps_impact_time() {
        let (_tmp, layout) = fixture();
        seed_impact(&layout, AT_0900);
        seed_scan(&layout, "{ this is not valid JSON");
        assert_eq!(
            compute_health_score(&layout),
            (95, Some(AT_0900.to_string()))
        );
    }

    #[test]
    fn compute_health_score_legacy_scan_file_alone_has_no_scan_time() {
        let (_tmp, layout) = fixture();
        seed_scan(&layout, LEGACY_SCAN_BODY);
        assert_eq!(compute_health_score(&layout), (60, None));
    }

    #[test]
    fn compute_health_score_corrupt_impact_still_gets_the_scan_stamp() {
        let (_tmp, layout) = fixture();
        seed_corrupt_impact(&layout);
        seed_scan(&layout, &scan_body(AT_1200));
        // corrupt impact: 100 - 40 = 60; the scan stamp still supplies the time
        assert_eq!(
            compute_health_score(&layout),
            (60, Some(AT_1200.to_string()))
        );
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// `fixture()` as a git repository with one commit; also returns its HEAD.
    /// `.ledgerful/` stays untracked and is filtered by the default patterns.
    fn repo_fixture() -> (TempDir, Layout, String) {
        let (tmp, layout) = fixture();
        git(tmp.path(), &["init", "-b", "main"]);
        std::fs::write(tmp.path().join("tracked.txt"), "one").unwrap();
        git(tmp.path(), &["add", "tracked.txt"]);
        git(tmp.path(), &["commit", "-m", "one"]);
        let (head, _) = get_head_info(&open_repo(tmp.path()).unwrap()).unwrap();
        (tmp, layout, head.unwrap())
    }

    fn seed_medium(layout: &Layout, head: &str) {
        seed_medium_of(layout, head, &[]);
    }

    fn seed_medium_of(layout: &Layout, head: &str, files: &[&str]) {
        let packet = ImpactPacket {
            timestamp_utc: AT_0900.to_string(),
            head_hash: Some(head.to_string()),
            risk_level: RiskLevel::Medium,
            changes: files
                .iter()
                .map(|file| ChangedFile {
                    path: file.into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        write_impact_report(layout, &packet).unwrap();
    }

    #[test]
    fn compute_health_score_clean_tree_ignores_a_medium_report() {
        let (_tmp, layout, head) = repo_fixture();
        seed_medium(&layout, &head);
        assert_eq!(
            compute_health_score(&layout),
            (100, Some(AT_0900.to_string()))
        );
    }

    #[test]
    fn compute_health_score_clean_tree_without_a_report_is_full() {
        let (_tmp, layout, _head) = repo_fixture();
        assert_eq!(compute_health_score(&layout), (100, None));
    }

    #[test]
    fn compute_health_score_changed_tree_takes_the_report_for_head() {
        let (tmp, layout, head) = repo_fixture();
        seed_medium_of(&layout, &head, &["new.txt"]);
        std::fs::write(tmp.path().join("new.txt"), "untracked").unwrap();
        // 100 - 30 (medium) = 70
        assert_eq!(
            compute_health_score(&layout),
            (70, Some(AT_0900.to_string()))
        );
    }

    #[test]
    fn compute_health_score_changed_tree_report_of_other_files_is_unknown() {
        let (tmp, layout, head) = repo_fixture();
        std::fs::write(tmp.path().join("tracked.txt"), "two").unwrap();
        for files in [vec!["new.txt"], vec!["new.txt", "tracked.txt"], vec![]] {
            seed_medium_of(&layout, &head, &files);
            assert_eq!(compute_health_score(&layout).0, 60, "{files:?}");
        }
        seed_medium_of(&layout, &head, &["tracked.txt"]);
        assert_eq!(compute_health_score(&layout).0, 70);
    }

    #[test]
    fn compute_health_score_changed_tree_report_for_another_head_is_unknown() {
        let (tmp, layout, _head) = repo_fixture();
        seed_medium_of(
            &layout,
            "0000000000000000000000000000000000000000",
            &["tracked.txt"],
        );
        std::fs::write(tmp.path().join("tracked.txt"), "two").unwrap();
        // 100 - 40 (unknown) = 60
        assert_eq!(
            compute_health_score(&layout),
            (60, Some(AT_0900.to_string()))
        );
    }

    #[test]
    fn compute_health_score_changed_tree_after_a_clean_marker_is_unknown() {
        let (tmp, layout, head) = repo_fixture();
        crate::state::reports::write_clean_tree_tombstone(&layout, Some(head), None).unwrap();
        assert_eq!(compute_health_score(&layout).0, 100);
        std::fs::write(tmp.path().join("tracked.txt"), "two").unwrap();
        assert_eq!(compute_health_score(&layout).0, 60);
    }

    #[test]
    fn compute_health_score_changed_tree_without_a_report_is_unknown() {
        let (tmp, layout, _head) = repo_fixture();
        std::fs::write(tmp.path().join("tracked.txt"), "two").unwrap();
        assert_eq!(compute_health_score(&layout), (60, None));
    }

    #[test]
    fn compute_health_score_without_git_takes_the_report_as_it_is() {
        let (_tmp, layout) = fixture();
        seed_medium(&layout, "abc123");
        assert_eq!(
            compute_health_score(&layout),
            (70, Some(AT_0900.to_string()))
        );
    }
}
