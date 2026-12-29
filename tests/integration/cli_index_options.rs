//! 0839: no option of `ledgerful index` is dropped because another one stands
//! beside it. These tests run the program.

use crate::common::{git_add_and_commit, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

/// An indexed project with a document, to which `b` was added afterwards.
fn stale_repo() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    fs::write(root.join("docs/guide.md"), "# Guide\n\nText.\n").unwrap();
    git_add_and_commit(root, "initial");
    succeed(root, &["init"]);
    succeed(root, &["index"]);
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();
    tmp
}

fn succeed(root: &Path, args: &[&str]) -> (String, String) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: {stdout}{stderr}");
    (stdout, stderr)
}

/// The whole of stdout as one JSON document.
fn document(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout}"))
}

fn indexed_b(root: &Path) -> bool {
    rusqlite::Connection::open(root.join(".ledgerful/state/ledger.db"))
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM project_symbols WHERE symbol_name = 'b')",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn exported(root: &Path) -> usize {
    fs::read_dir(root.join(".ledgerful/docs")).map_or(0, Iterator::count)
}

#[test]
#[allow(non_snake_case)]
fn check_checks_and_writes_nothing_beside_options_that_write__slow() {
    let tmp = stale_repo();
    let root = tmp.path();
    let (_, _, alone) = run_cli_isolated(root, &["index", "--check", "--strict"]);
    assert_eq!(alone, 1);
    for option in ["--docs", "--semantic", "--export-docs", "--contracts"] {
        let (stdout, stderr, code) =
            run_cli_isolated(root, &["index", "--check", "--strict", option]);
        assert_eq!(code, alone, "{option}: {stdout}{stderr}");
        assert!(stderr.contains("Not run"), "{option}: {stderr}");
        assert!(stderr.contains(option), "{option}: {stderr}");
    }
    let (stdout, _, code) = run_cli_isolated(root, &["index", "--check", "--json", "--docs"]);
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(document(&stdout)["kind"], "indexCheck");
    assert!(!indexed_b(root));
    assert_eq!(exported(root), 0);
}

#[test]
#[allow(non_snake_case)]
fn docs_beside_another_step_runs_both__slow() {
    for step in ["--export-docs", "--contracts", "--incremental", "--full"] {
        let tmp = stale_repo();
        let root = tmp.path();
        let (stdout, stderr) = succeed(root, &["index", "--docs", step, "--json"]);
        // The document of the main path, not of the docs part.
        let main = document(&stdout);
        assert!(main.get("scip").is_some(), "{step}: {stdout}");
        assert!(main.get("kind").is_none(), "{step}: {stdout}");
        assert!(indexed_b(root), "{step}");
        assert!(
            stderr.contains("Docs indexed") || stderr.contains("skipping doc index"),
            "{step}: {stderr}"
        );
        assert_eq!(exported(root) > 0, step == "--export-docs", "{step}");
    }
}

#[test]
#[allow(non_snake_case)]
fn docs_with_json_prints_one_document__slow() {
    let tmp = stale_repo();
    let root = tmp.path();
    let (stdout, _) = succeed(root, &["index", "--docs", "--json"]);
    assert_eq!(document(&stdout)["kind"], "indexDocs");
    // Alone it still runs only its own part.
    assert!(!indexed_b(root));
    let (stdout, _) = succeed(root, &["index", "--docs", "--analyze-graph", "--json"]);
    document(&stdout);
    assert!(indexed_b(root));
}

/// A first part that fails ends the run before the main path. This also holds
/// without 0839: it checks that nothing changed.
#[test]
#[allow(non_snake_case)]
fn a_refused_semantic_part_stops_the_run__slow() {
    let tmp = stale_repo();
    let root = tmp.path();
    let (stdout, stderr, code) = run_cli_isolated(root, &["index", "--semantic", "--export-docs"]);
    assert_ne!(code, 0, "{stdout}{stderr}");
    assert!(!indexed_b(root));
    assert_eq!(exported(root), 0);
}
