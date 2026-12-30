//! Track 0829: `--paths` takes full paths and refuses paths outside the repository.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use ledgerful::state::layout::Layout;
use ledgerful::state::storage::StorageManager;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const CHANGE_CONTEXT: &[&str] = &["change-context", "--json"];
const IMPACT: &[&str] = &["impact", "--json"];
const SCAN_IMPACT: &[&str] = &["scan", "--impact", "--json"];

fn repo() -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/app.ts"),
        "export const key = process.env.API_KEY;\n",
    )
    .unwrap();
    git_add_and_commit(&root, "init");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();
    (tmp, root)
}

fn run(dir: &Path, command: &[&str], path: &str) -> (String, String, i32) {
    let mut args = command.to_vec();
    args.extend(["--paths", path]);
    run_cli_isolated(dir, &args)
}

/// The parts of the answer that depend on which file was recognized.
fn answer(dir: &Path, command: &[&str], path: &str) -> Value {
    let (stdout, stderr, code) = run(dir, command, path);
    assert_eq!(code, 0, "{command:?} {path}: stderr={stderr}");
    let json: Value = serde_json::from_str(stdout.trim()).expect("stdout must be pure JSON");
    serde_json::json!([
        json["riskLevel"],
        json["riskReasons"],
        json["readSet"],
        json["prospectivePaths"],
        json["changes"],
    ])
}

fn same_as_short(command: &[&str]) {
    let (_tmp, root) = repo();
    let short = answer(&root, command, "src/app.ts");
    let full = root.join("src/app.ts").to_string_lossy().into_owned();
    assert_eq!(answer(&root, command, &full), short);
    // Both are relative to the root, also from a subfolder.
    assert_eq!(answer(&root.join("src"), command, &full), short);
    assert_eq!(answer(&root.join("src"), command, "src/app.ts"), short);
    #[cfg(windows)]
    assert_eq!(answer(&root, command, "SRC\\App.TS"), short);
}

fn refuses_outside(command: &[&str]) {
    let (tmp, root) = repo();
    let outside = tmp.path().join("other.ts").to_string_lossy().into_owned();
    for path in [outside.as_str(), "../other.ts"] {
        let (stdout, stderr, code) = run(&root, command, path);
        assert_eq!(code, 1, "{command:?} {path}: stdout={stdout}");
        assert!(!stdout.contains("riskLevel"), "{stdout}");
        // The report may wrap long lines.
        let plain: String = stderr
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '│')
            .collect();
        assert!(plain.contains("isoutsidetherepository"), "{stderr}");
        assert!(plain.contains("other.ts"), "{stderr}");
    }
}

#[test]
fn change_context_takes_a_full_path() {
    same_as_short(CHANGE_CONTEXT);
}

#[test]
fn impact_takes_a_full_path() {
    same_as_short(IMPACT);
}

#[test]
fn scan_impact_takes_a_full_path() {
    same_as_short(SCAN_IMPACT);
}

#[test]
fn change_context_refuses_a_path_outside() {
    refuses_outside(CHANGE_CONTEXT);
}

#[test]
fn impact_refuses_a_path_outside() {
    refuses_outside(IMPACT);
}

#[test]
fn scan_impact_refuses_a_path_outside() {
    refuses_outside(SCAN_IMPACT);
}

/// Track 0859: a path that is not there is named.
#[test]
#[allow(non_snake_case)]
fn a_path_that_is_not_there_is_named__slow() {
    let (_tmp, root) = repo();
    fs::write(root.join("src/old.ts"), "export const old = 1;\n").unwrap();
    git_add_and_commit(&root, "old");
    fs::remove_file(root.join("src/old.ts")).unwrap();

    let named =
        "; not in this project: nope.js (analyzed as a planned new file; check the spelling)";
    for command in [CHANGE_CONTEXT, IMPACT, SCAN_IMPACT] {
        let (stdout, stderr, code) = run(&root, command, "src/app.ts,src/old.ts,nope.js");
        assert_eq!(code, 0, "{command:?}: {stderr}");
        let json: Value = serde_json::from_str(stdout.trim()).unwrap();
        let note = json["scopeNote"].as_str().unwrap();
        assert!(note.ends_with(named), "{command:?}: {note}");
    }
    let (stdout, stderr, code) = run(&root, &["change-context"], "nope.js");
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains(named), "{stdout}");
    let (stdout, stderr, code) = run(&root, &["change-context"], "src/old.ts");
    assert_eq!(code, 0, "{stderr}");
    assert!(!stdout.contains("not in this project"), "{stdout}");

    for (entity, noted) in [
        ("lib/nope.js", true),
        ("src/app.ts", false),
        ("feature-x", false),
    ] {
        let args = [
            "ledger",
            "start",
            entity,
            "--category",
            "FEATURE",
            "--message",
            "x",
            "--force",
        ];
        let (stdout, stderr, code) = run_cli_isolated(&root, &args);
        assert_eq!(code, 0, "{entity}: {stderr}");
        assert!(stdout.starts_with("Transaction started: "), "{stdout}");
        assert!(!stdout.contains("note:"), "{stdout}");
        assert_eq!(
            stderr.contains(&format!("note: no file or folder {entity} in this project")),
            noted,
            "{entity}: {stderr}"
        );
        assert_eq!(stderr.contains("note: no file"), noted, "{stderr}");
    }
}
