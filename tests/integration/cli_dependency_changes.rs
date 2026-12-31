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

/// 0872: a `require` of `go.mod` too.
#[test]
#[allow(non_snake_case)]
fn a_go_requirement_is_named__slow() {
    const GO_MOD: &str = "module ex.com/m\n\ngo 1.22\n";
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    fs::write(root.join(".git/info/exclude"), "home/\n").unwrap();
    fs::write(root.join("go.mod"), GO_MOD).unwrap();
    fs::write(root.join("main.go"), "package main\n\nfunc main() {}\n").unwrap();
    git_add_and_commit(root, "first");
    let run = |args: &[&str]| {
        let (stdout, stderr, code) = run_cli_isolated(root, args);
        assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
        stdout
    };
    run(&["init"]);

    fs::write(
        root.join("go.mod"),
        format!("{GO_MOD}\nrequire github.com/a/new v0.1.0\n"),
    )
    .unwrap();
    let expected = "Dependency added: github.com/a/new v0.1.0";
    for args in [
        &["change-context", "--json"][..],
        &["scan", "--impact", "--json"],
    ] {
        let report: Value = serde_json::from_str(run(args).trim()).unwrap();
        let reasons = report["riskReasons"].as_array().unwrap();
        assert!(reasons.iter().any(|r| r == expected), "{args:?}: {report}");
    }
}
