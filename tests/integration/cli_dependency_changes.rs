//! 0769: a changed manifest names the dependencies that differ.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use tempfile::tempdir;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

#[test]
#[allow(non_snake_case)]
fn change_context_names_an_added_dependency__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    fs::write(root.join(".git/info/exclude"), "home/\n").unwrap();
    fs::write(root.join("Cargo.toml"), MANIFEST).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    git_add_and_commit(root, "first");
    let (stdout, stderr, code) = run_cli_isolated(root, &["init"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    fs::write(
        root.join("Cargo.toml"),
        format!("{MANIFEST}\n[dependencies]\nserde = \"1\"\n"),
    )
    .unwrap();
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let context: Value = serde_json::from_str(stdout.trim()).unwrap();
    let reasons = context["riskReasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|r| r == "Dependency added: serde 1"),
        "{context}"
    );
}
