//! 0893: a call graph of another commit is said to be one, and names no caller
//! file that does not exist.

use crate::common::{
    git_add_and_commit, git_cmd, nested_repo_root, run_cli_isolated, setup_git_repo,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const WARNING: &str = "The call graph was built at";
const LEFT_OUT: &str = "1 caller file that does not exist here was left out.";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn json(root: &Path, args: &[&str]) -> Value {
    serde_json::from_str(ledgerful(root, args).trim()).unwrap()
}

/// Commit one has `price` and one caller, commit two adds `src/late.js`.
fn two_commits() -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(
        &root,
        ".git/info/exclude",
        "home/\n.ledgerful/\n.gitignore\n",
    );
    write(
        &root,
        "package.json",
        "{\"name\":\"a\",\"version\":\"1.0.0\"}\n",
    );
    write(
        &root,
        "src/a.js",
        "export function price(a) {\n  return a;\n}\n",
    );
    write(
        &root,
        "src/old.js",
        "import { price } from \"./a.js\";\nexport function old() {\n  return price(1);\n}\n",
    );
    git_add_and_commit(&root, "one");
    write(
        &root,
        "src/late.js",
        "import { price } from \"./a.js\";\nexport function late() {\n  return price(2);\n}\n",
    );
    git_add_and_commit(&root, "two");
    (tmp, root)
}

/// Index the checked-out commit. No hook may index again later.
fn index_here(root: &Path) {
    ledgerful(root, &["init"]);
    for hook in ["post-checkout", "post-commit", "pre-commit", "commit-msg"] {
        let _ = fs::remove_file(root.join(".git/hooks").join(hook));
    }
    ledgerful(root, &["index"]);
}

fn edit_price(root: &Path) {
    write(
        root,
        "src/a.js",
        "export function price(a) {\n  return a + 1;\n}\n",
    );
}

fn context(root: &Path) -> Value {
    json(root, &["change-context", "--json", "--detail", "standard"])
}

fn read_paths(report: &Value) -> Vec<&str> {
    report["readSet"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect()
}

fn calls_status(report: &Value) -> &str {
    report["freshness"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "calls")
        .and_then(|row| row["status"].as_str())
        .unwrap_or("no calls row")
}

fn graph_warning(warnings: &Value) -> Option<&str> {
    warnings
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|warning| warning.starts_with(WARNING))
}

#[test]
#[allow(non_snake_case)]
fn older_commit__caller_file_that_is_gone__is_left_out_and_counted__slow() {
    let (_tmp, root) = two_commits();
    index_here(&root);
    git_cmd(&root, &["checkout", "-q", "-b", "side", "HEAD~1"]);
    edit_price(&root);

    let report = context(&root);
    assert_eq!(calls_status(&report), "stale", "{report:#}");
    let warning = graph_warning(&report["analysisWarnings"]).unwrap_or_default();
    assert!(warning.contains("1 code file differs"), "{report:#}");
    assert!(warning.ends_with(LEFT_OUT), "{report:#}");
    let paths = read_paths(&report);
    assert!(paths.contains(&"src/old.js"), "{report:#}");
    assert!(!paths.contains(&"src/late.js"), "{report:#}");
    assert!(
        !report["riskReasons"].to_string().contains("late calls"),
        "{report:#}"
    );

    let impact = json(&root, &["scan", "--impact", "--json"]);
    let warning = graph_warning(&impact["analysisWarnings"]).unwrap_or_default();
    assert!(warning.ends_with(LEFT_OUT), "{impact:#}");
    assert!(
        !impact["blastRadius"].to_string().contains("late.js"),
        "{impact:#}"
    );

    ledgerful(&root, &["index", "--incremental"]);
    let report = context(&root);
    assert_eq!(calls_status(&report), "available", "{report:#}");
    assert!(
        graph_warning(&report["analysisWarnings"]).is_none(),
        "{report:#}"
    );
    assert!(read_paths(&report).contains(&"src/old.js"), "{report:#}");
}

#[test]
#[allow(non_snake_case)]
fn newer_commit__unindexed_caller__is_announced__slow() {
    let (_tmp, root) = two_commits();
    git_cmd(&root, &["checkout", "-q", "-b", "side", "HEAD~1"]);
    index_here(&root);
    git_cmd(&root, &["checkout", "-q", "-"]);
    edit_price(&root);

    let report = context(&root);
    assert_eq!(calls_status(&report), "stale", "{report:#}");
    let warning = graph_warning(&report["analysisWarnings"]).unwrap_or_default();
    assert!(warning.contains("1 code file differs"), "{report:#}");
    assert!(!warning.contains("left out"), "{report:#}");

    ledgerful(&root, &["index", "--incremental"]);
    let report = context(&root);
    assert_eq!(calls_status(&report), "available", "{report:#}");
    assert!(
        graph_warning(&report["analysisWarnings"]).is_none(),
        "{report:#}"
    );
    assert!(read_paths(&report).contains(&"src/late.js"), "{report:#}");
}

#[test]
#[allow(non_snake_case)]
fn newer_commit__only_a_document__gives_no_warning__slow() {
    let (_tmp, root) = two_commits();
    index_here(&root);
    write(&root, "notes.md", "text\n");
    git_add_and_commit(&root, "three");
    edit_price(&root);

    let report = context(&root);
    assert_eq!(calls_status(&report), "available", "{report:#}");
    assert!(
        graph_warning(&report["analysisWarnings"]).is_none(),
        "{report:#}"
    );
    assert!(read_paths(&report).contains(&"src/late.js"), "{report:#}");
}

#[test]
#[allow(non_snake_case)]
fn range_reports__graph_of_another_commit__say_so__slow() {
    let (_tmp, root) = two_commits();
    git_cmd(&root, &["checkout", "-q", "-b", "side", "HEAD~1"]);
    index_here(&root);
    git_cmd(&root, &["checkout", "-q", "-"]);

    let review = json(
        &root,
        &["review", "HEAD~1..HEAD", "--json", "--timeout", "0"],
    );
    let notes = &review["blast"]["honestyNotes"];
    assert!(graph_warning(notes).is_some(), "{review:#}");

    let pr = json(&root, &["scan", "--pr", "HEAD~1..HEAD", "--format", "json"]);
    assert!(graph_warning(&pr["analysisWarnings"]).is_some(), "{pr:#}");
}

#[test]
#[allow(non_snake_case)]
fn unknown_index_commit__is_stale_and_keeps_every_caller__slow() {
    let (_tmp, root) = two_commits();
    index_here(&root);
    git_cmd(&root, &["commit", "-q", "--amend", "-m", "other"]);
    git_cmd(&root, &["reflog", "expire", "--expire=now", "--all"]);
    git_cmd(&root, &["gc", "-q", "--prune=now"]);
    edit_price(&root);

    let report = context(&root);
    assert_eq!(calls_status(&report), "stale", "{report:#}");
    let warning = graph_warning(&report["analysisWarnings"]).unwrap_or_default();
    assert!(warning.contains("git cannot compare it"), "{report:#}");
    let paths = read_paths(&report);
    assert!(paths.contains(&"src/old.js"), "{report:#}");
    assert!(paths.contains(&"src/late.js"), "{report:#}");
}

#[test]
#[allow(non_snake_case)]
fn range_head_not_checked_out__its_files_decide__slow() {
    let (_tmp, root) = two_commits();
    index_here(&root);
    git_cmd(&root, &["checkout", "-q", "-b", "side", "HEAD~1"]);
    edit_price(&root);
    git_add_and_commit(&root, "change");
    git_cmd(&root, &["checkout", "-q", "-"]);
    // On disk, but not in the head of the range.
    assert!(root.join("src/late.js").exists());

    let review = json(
        &root,
        &["review", "HEAD~1..side", "--json", "--timeout", "0"],
    );
    let warning = graph_warning(&review["blast"]["honestyNotes"]).unwrap_or_default();
    assert!(warning.ends_with(LEFT_OUT), "{review:#}");
    assert_eq!(review["blast"]["edges"], 1, "{review:#}");
}
