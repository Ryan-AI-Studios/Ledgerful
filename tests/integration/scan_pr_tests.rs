use ledgerful::commands::scan::execute_scan;
use std::fs;
use std::process::Command;
use tempfile::tempdir;

use crate::common::{DirGuard, git_add_and_commit, setup_git_repo};

fn git_cmd(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success());
}

fn run_pr_scan_json(dir: &std::path::Path, range: &str) -> (serde_json::Value, miette::Result<()>) {
    let _guard = DirGuard::new(dir);
    let out_path = dir.join("__pr_scan_output__.json");
    let result = execute_scan(
        false,
        false,
        false,
        Some(out_path.clone()),
        None,
        Some(range.into()),
        Some("json".into()),
    );
    let parsed = if out_path.exists() {
        let content = fs::read_to_string(&out_path).unwrap();
        serde_json::from_str(&content).unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    (parsed, result)
}

#[test]
fn pr_scan_json_emits_schema_version_and_sorted_changes() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]").unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn f() {}").unwrap();
    git_add_and_commit(root, "add files");

    let (parsed, result) = run_pr_scan_json(root, "HEAD~1...HEAD");
    result.unwrap();

    assert_eq!(parsed["schemaVersion"], 2);
    assert_eq!(parsed["baseRef"], "HEAD~1");
    assert_eq!(parsed["headRef"], "HEAD");
    assert!(parsed["headHash"].as_str().is_some());
    let changes = parsed["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    let paths: Vec<&str> = changes
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["Cargo.toml", "src/lib.rs"]);
    let risk = parsed["riskLevel"].as_str().unwrap();
    assert!(matches!(risk, "low" | "medium" | "high"));
    // Schema v2 history signals present; no author names.
    assert!(parsed["historyWindowCommits"].as_u64().unwrap() >= 1);
    assert_eq!(parsed["historyTruncated"], false);
    for c in changes {
        assert!(c["churn"].as_u64().unwrap() >= 1);
        assert!(c.get("isSensitive").and_then(|v| v.as_bool()).is_some());
    }
    // 0115 / 0118: testGaps + affectedFlows always present; no ledger.db → unavailable.
    // Soft-open must not create ledger.db (scan may write reports under .ledgerful/).
    assert_eq!(parsed["testGaps"]["status"], "unavailable");
    assert_eq!(parsed["affectedFlows"]["status"], "unavailable");
    assert_eq!(parsed["affectedFlows"]["flowCount"], 0);
    assert!(
        !root
            .join(".ledgerful")
            .join("state")
            .join("ledger.db")
            .exists(),
        "scan --pr soft-open must not create ledger.db"
    );
    let raw = serde_json::to_string(&parsed).unwrap();
    assert!(!raw.contains("lastContributor"));
    assert!(!raw.contains("\"author\""));
}

#[test]
fn pr_scan_is_deterministic_except_generated_at() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "").unwrap();
    fs::write(root.join("src/b.rs"), "").unwrap();
    git_add_and_commit(root, "add files");

    let (first, _) = run_pr_scan_json(root, "HEAD~1...HEAD");
    let (second, _) = run_pr_scan_json(root, "HEAD~1...HEAD");

    // Remove volatile generatedAt before comparing.
    let mut a = first.clone();
    let mut b = second.clone();
    a.as_object_mut().unwrap().remove("generatedAt");
    b.as_object_mut().unwrap().remove("generatedAt");
    assert_eq!(
        a, b,
        "PR scan output should be deterministic except generatedAt"
    );
}

#[test]
fn pr_scan_risk_low_for_small_change_set() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/one.rs"), "").unwrap();
    git_add_and_commit(root, "add file");

    let (parsed, result) = run_pr_scan_json(root, "HEAD~1...HEAD");
    result.unwrap();

    assert_eq!(parsed["riskLevel"], "low");
    assert!(parsed["riskReasons"].as_array().unwrap().is_empty());
}

#[test]
fn pr_scan_risk_medium_for_ten_changes() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::create_dir_all(root.join("src")).unwrap();
    for i in 0..10 {
        fs::write(root.join(format!("src/file{}.rs", i)), "").unwrap();
    }
    git_add_and_commit(root, "add files");

    let (parsed, result) = run_pr_scan_json(root, "HEAD~1...HEAD");
    result.unwrap();

    assert_eq!(parsed["riskLevel"], "medium");
    assert!(
        parsed["riskReasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("10 files changed"))
    );
}

#[test]
fn pr_scan_risk_high_for_thirty_changes() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::create_dir_all(root.join("src")).unwrap();
    for i in 0..30 {
        fs::write(root.join(format!("src/file{}.rs", i)), "").unwrap();
    }
    git_add_and_commit(root, "add files");

    let (parsed, result) = run_pr_scan_json(root, "HEAD~1...HEAD");
    result.unwrap();

    assert_eq!(parsed["riskLevel"], "high");
}

#[test]
fn pr_scan_risk_high_for_sensitive_path() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::write(root.join("Cargo.toml"), "[package]").unwrap();
    git_add_and_commit(root, "add manifest");

    let (parsed, result) = run_pr_scan_json(root, "HEAD~1...HEAD");
    result.unwrap();

    assert_eq!(parsed["riskLevel"], "high");
    assert!(
        parsed["riskReasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("sensitive path"))
    );
}

#[test]
fn pr_scan_detects_renamed_file() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("old.txt"), "old").unwrap();
    git_add_and_commit(root, "add old");

    fs::rename(root.join("old.txt"), root.join("new.txt")).unwrap();
    git_cmd(root, &["add", "-A"]);
    git_cmd(root, &["commit", "-m", "rename file"]);

    let (parsed, result) = run_pr_scan_json(root, "HEAD~1...HEAD");
    result.unwrap();

    let changes = parsed["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    let change = &changes[0];
    assert_eq!(change["changeType"], "renamed");
    assert_eq!(change["path"], "new.txt");
    assert_eq!(change["oldPath"], "old.txt");
}

#[test]
fn pr_scan_missing_base_commit_gives_fetch_depth_hint() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    let (parsed, result) = run_pr_scan_json(root, "nonexistent-ref-12345...HEAD");
    assert!(result.is_err(), "expected an error for missing base commit");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("fetch-depth: 0"),
        "expected fetch-depth hint, got: {err}"
    );
    assert_eq!(parsed, serde_json::Value::Null);
}

#[test]
fn pr_scan_missing_full_sha_base_commit_gives_fetch_depth_hint() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    let fake_sha = "0123456789abcdef0123456789abcdef01234567";
    let range = format!("{}...HEAD", fake_sha);
    let (parsed, result) = run_pr_scan_json(root, &range);
    assert!(
        result.is_err(),
        "expected an error for missing full-sha base commit"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("fetch-depth: 0"),
        "expected fetch-depth hint for full-sha missing base, got: {err}"
    );
    assert_eq!(parsed, serde_json::Value::Null);
}

#[test]
fn pr_scan_with_impact_is_mutually_exclusive() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    let _guard = DirGuard::new(root);
    let result = execute_scan(
        true,
        false,
        false,
        None,
        None,
        Some("HEAD~1...HEAD".into()),
        Some("json".into()),
    );

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("mutually exclusive"),
        "expected mutual exclusion error, got: {err}"
    );
}

// Golden-output test for `scan --pr --format json`.
//
// We build a deterministic git fixture with known changes, strip the volatile
// `generatedAt` field, and compare the rest byte-for-byte to a canonical JSON
// fixture. `headHash` and `branchName` are also fixture-dependent (they depend
// on the actual git commit hash and active branch), so they are replaced with
// sentinel placeholders before comparison; the test separately asserts that
// `headHash` is a 40-character hex SHA and that `branchName` is a non-empty
// string.
#[test]
fn pr_scan_golden_output_matches_fixture() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/foo.rs"), "// old\n").unwrap();
    git_add_and_commit(root, "base: foo");

    fs::write(root.join("src/foo.rs"), "// new\n").unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"fixture\"\n").unwrap();
    fs::write(root.join("src/old.rs"), "pub fn old() {}\n").unwrap();
    git_cmd(root, &["add", "-A"]);
    git_cmd(root, &["commit", "-m", "modify add old"]);

    fs::rename(root.join("src/old.rs"), root.join("src/new.rs")).unwrap();
    git_cmd(root, &["add", "-A"]);
    git_cmd(root, &["commit", "-m", "rename old to new"]);

    // Git's `diff --name-status A...B` does not detect renames across the full
    // PR range when the file was added inside the range (it reports an add of
    // the new path and a delete of the old path). To keep the golden fixture
    // stable and deterministic we avoid relying on cross-commit rename
    // detection and instead assert the rename is visible at the single-commit
    // boundary and that the aggregate range reports the same set of paths.
    let (parsed, result) = run_pr_scan_json(root, "HEAD~2...HEAD");
    result.unwrap();

    assert_eq!(parsed["schemaVersion"], 2);
    assert_eq!(parsed["baseRef"], "HEAD~2");
    assert_eq!(parsed["headRef"], "HEAD");
    assert!(
        parsed["headHash"].as_str().is_some_and(|h| h.len() == 40),
        "expected a full 40-char SHA headHash"
    );
    assert!(
        parsed["branchName"].as_str().is_some_and(|b| !b.is_empty()),
        "expected a non-empty branchName"
    );
    // treeClean reflects diff emptiness for the PR range, which is deterministic
    // for this fixture: three changes are present, so it must be false.
    assert_eq!(
        parsed["treeClean"], false,
        "expected treeClean false for a non-empty PR diff"
    );
    assert_eq!(parsed["changeCount"], 3);
    assert_eq!(parsed["riskLevel"], "high");
    // 3 commits in the fixture → full-window walk of 3, not truncated.
    assert_eq!(parsed["historyWindowCommits"], 3);
    assert_eq!(parsed["historyTruncated"], false);

    let mut normalized = parsed.clone();
    let obj = normalized.as_object_mut().unwrap();
    obj.remove("generatedAt");
    obj.insert("headHash".into(), "__HEAD_HASH__".into());
    obj.insert("branchName".into(), "__BRANCH_NAME__".into());
    // treeClean is asserted above; remove it from the fixture comparison so the
    // expected JSON does not hide a regression in diff-emptiness logic.
    obj.remove("treeClean");
    // lastCommitAt depends on wall-clock commit times; normalize per change.
    if let Some(changes) = obj.get_mut("changes").and_then(|c| c.as_array_mut()) {
        for change in changes {
            if let Some(cobj) = change.as_object_mut()
                && cobj.contains_key("lastCommitAt")
            {
                cobj.insert("lastCommitAt".into(), "__LAST_COMMIT_AT__".into());
            }
        }
    }

    let expected = serde_json::json!({
        "schemaVersion": 2,
        "baseRef": "HEAD~2",
        "headRef": "HEAD",
        "headHash": "__HEAD_HASH__",
        "branchName": "__BRANCH_NAME__",
        "changeCount": 3,
        "changes": [
            {
                "path": "Cargo.toml",
                "changeType": "added",
                "churn": 1,
                "lastCommitAt": "__LAST_COMMIT_AT__",
                "isSensitive": true
            },
            {
                "path": "src/foo.rs",
                "changeType": "modified",
                "churn": 2,
                "lastCommitAt": "__LAST_COMMIT_AT__",
                "isSensitive": false
            },
            {
                "path": "src/new.rs",
                "changeType": "added",
                "churn": 1,
                "lastCommitAt": "__LAST_COMMIT_AT__",
                "isSensitive": false
            }
        ],
        "riskLevel": "high",
        "riskReasons": ["sensitive path touched: Cargo.toml"],
        "analysisWarnings": [],
        "scopeNote": "selected range is nonempty; treeClean is range emptiness, not working-tree dirtiness",
        "historyWindowCommits": 3,
        "historyTruncated": false,
        "testGaps": {
            "status": "unavailable",
            "sourceSeedCount": 0,
            "mappedCount": 0,
            "fileMappedCount": 0,
            "unmappedCount": 0,
            "unmappedCapped": false,
            "unmappedTotal": 0,
            "unmapped": [],
            "mappedSample": [],
            "notes": [
                "LCOV COVERAGE mapping kind does not currently persist (DDL NOT NULL on test_symbol_id)",
                "Structural test_mapping and script FILE_USE links only (IMPORT/NAMING_CONVENTION/SAME_FILE/MODULE/FILE_USE); not line coverage"
            ]
        },
        "affectedFlows": {
            "status": "unavailable",
            "flowCount": 0,
            "flowCapped": false,
            "flowTotal": 0,
            "flows": [],
            "notes": [
                "Registered HTTP routes only (api_routes); not distributed traces or CRG-style call-chain flows."
            ]
        }
    });

    assert_eq!(
        normalized, expected,
        "golden PR scan output did not match canonical fixture (generatedAt removed, volatile fields normalized)"
    );

    // No author identity in the PR JSON surface.
    let raw = serde_json::to_string(&parsed).unwrap();
    assert!(!raw.contains("lastContributor"));
    assert!(!raw.contains("\"author\""));

    // The single-commit rename boundary still reports the rename correctly.
    let (rename_parsed, rename_result) = run_pr_scan_json(root, "HEAD~1...HEAD");
    rename_result.unwrap();
    let rename_changes = rename_parsed["changes"].as_array().unwrap();
    assert_eq!(rename_changes.len(), 1);
    assert_eq!(rename_changes[0]["changeType"], "renamed");
    assert_eq!(rename_changes[0]["path"], "src/new.rs");
    assert_eq!(rename_changes[0]["oldPath"], "src/old.rs");
}

#[test]
fn pr_scan_json_out_writes_same_payload_to_file() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    git_add_and_commit(root, "add file");

    let out_path = root.join("pr-scan.json");
    {
        let _guard = DirGuard::new(root);
        execute_scan(
            false,
            false,
            false,
            Some(out_path.clone()),
            None,
            Some("HEAD~1...HEAD".into()),
            Some("json".into()),
        )
        .unwrap();
    }

    let file_content = fs::read_to_string(&out_path).unwrap();
    let file_parsed: serde_json::Value = serde_json::from_str(&file_content).unwrap();
    assert_eq!(file_parsed["baseRef"], "HEAD~1");
    assert_eq!(file_parsed["schemaVersion"], 2);
    assert!(file_parsed.get("historyWindowCommits").is_some());
    assert!(file_parsed.get("historyTruncated").is_some());
}

#[test]
#[serial_test::serial]
fn pr_scan_backward_compat_base_ref_impact_json_still_works() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    git_add_and_commit(root, "add file");

    let out_path = root.join("impact.json");
    {
        let _guard = DirGuard::new(root);
        execute_scan(
            true,
            false,
            true,
            Some(out_path.clone()),
            Some("HEAD~1".to_string()),
            None,
            None,
        )
        .unwrap();
    }

    let content = fs::read_to_string(&out_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed["schemaVersion"], "v1");
    assert!(parsed["changes"].is_array());
}

#[test]
fn pr_scan_rejects_empty_pr_range() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    let _guard = DirGuard::new(root);
    let result = execute_scan(
        false,
        false,
        false,
        None,
        None,
        Some("".into()),
        Some("json".into()),
    );

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("must not be empty"),
        "expected empty range error, got: {err}"
    );
}

#[test]
fn pr_scan_rejects_unknown_format() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    let _guard = DirGuard::new(root);
    let result = execute_scan(
        false,
        false,
        false,
        None,
        None,
        Some("main...HEAD".into()),
        Some("xml".into()),
    );

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("unsupported --format"),
        "expected unsupported format error, got: {err}"
    );
}

#[test]
fn pr_scan_rejects_incompatible_flags() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    let _guard = DirGuard::new(root);

    // --summary with --pr is not allowed.
    let result = execute_scan(
        false,
        true, // summary
        false,
        None,
        None,
        Some("HEAD~1...HEAD".into()),
        Some("text".into()),
    );
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not compatible with --pr"),
        "expected --summary rejection, got: {err}"
    );

    // --json with --pr is not allowed.
    let result = execute_scan(
        false,
        false,
        true, // json
        None,
        None,
        Some("HEAD~1...HEAD".into()),
        Some("json".into()),
    );
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not compatible with --pr"),
        "expected --json rejection, got: {err}"
    );

    // --out with --pr --format text is not allowed.
    let result = execute_scan(
        false,
        false,
        false,
        Some(root.join("report.json")),
        None,
        Some("HEAD~1...HEAD".into()),
        Some("text".into()),
    );
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("--out with --pr requires --format json"),
        "expected --out+text rejection, got: {err}"
    );

    // --format without --pr is not allowed.
    let result = execute_scan(false, false, false, None, None, None, Some("json".into()));
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("--format requires --pr"),
        "expected --format-without-pr rejection, got: {err}"
    );

    // Explicit --format text without --pr is also rejected (R4 codex finding:
    // previously the default_value="text" made --format text indistinguishable
    // from the absent flag, so it bypassed validation).
    let result = execute_scan(false, false, false, None, None, None, Some("text".into()));
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("--format requires --pr"),
        "expected --format text-without-pr rejection, got: {err}"
    );

    // --pr and --base-ref together are not allowed.
    let result = execute_scan(
        false,
        false,
        false,
        None,
        Some("HEAD~1".into()),
        Some("HEAD~1...HEAD".into()),
        Some("text".into()),
    );
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("--pr and --base-ref are mutually exclusive"),
        "expected pr+base-ref rejection, got: {err}"
    );
}

#[test]
fn pr_scan_same_base_and_head_yields_empty_low_risk() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);

    fs::write(root.join("base.txt"), "base content").unwrap();
    git_add_and_commit(root, "base commit");

    let (parsed, result) = run_pr_scan_json(root, "HEAD...HEAD");
    result.unwrap();

    assert_eq!(parsed["changeCount"], 0);
    assert_eq!(parsed["riskLevel"], "low");
    assert_eq!(parsed["treeClean"], true);
    assert!(
        parsed.get("scopeNote").is_none(),
        "empty range must omit scopeNote: {parsed}"
    );
}

// This test asserts that the scan --pr code path adds zero new network code.
// It walks `src/commands/scan*` files natively (no `rg` dependency — CI runners
// may not have ripgrep on PATH) and checks for the network crate names. Docs and
// tests are intentionally allowed to name `ureq`, `reqwest`, and
// `tokio_tungstenite` when documenting the no-network invariant; the invariant
// applies to production code, not prose.
#[test]
fn pr_scan_no_network_code_in_src() {
    use std::fs;

    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let commands_dir = manifest_dir.join("src").join("commands");

    let scan_files: Vec<std::path::PathBuf> = fs::read_dir(&commands_dir)
        .expect("src/commands should be readable")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("scan"))
        })
        .collect();

    let network_patterns = ["ureq", "reqwest", "tokio_tungstenite"];
    let mut hits: Vec<String> = Vec::new();
    for file in &scan_files {
        let contents = fs::read_to_string(file).unwrap_or_default();
        for (idx, line) in contents.lines().enumerate() {
            for pat in network_patterns {
                if line.contains(pat) {
                    hits.push(format!("{}:{}: {}", file.display(), idx + 1, line.trim()));
                }
            }
        }
    }

    assert!(
        hits.is_empty(),
        "scan --pr code path must contain no network code, found: {:?}",
        hits
    );
}
