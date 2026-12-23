//! 0734: the full plan applies the path rules of the change in the work tree,
//! with or without a saved impact report.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

use crate::common::{git_add_and_commit_no_verify, git_cmd, nested_repo_root, setup_git_repo};

const API: &str = "python -m pytest api";
const DOCS: &str = "python -m pytest docs";
const GLOBAL: &str = "python -m pytest smoke";
const NOT_APPLIED: &str = "Path rules in rules.toml were not applied";
const FULL_DRY_JSON: [&str; 4] = ["--scope", "full", "--dry-run", "--json"];

fn ledgerful(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(args)
        .current_dir(root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_STATE_DIR")
        .output()
        .expect("spawn ledgerful")
}

fn verify_json(root: &Path, args: &[&str]) -> serde_json::Value {
    let mut all = vec!["verify"];
    all.extend_from_slice(args);
    let out = ledgerful(root, &all);
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "one JSON object expected: {err}; stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn commands(value: &serde_json::Value) -> Vec<String> {
    value["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|step| step["command"].as_str().expect("command").to_string())
        .collect()
}

/// Whether `--health` looks for the program of the path rules.
fn health_wants_python(root: &Path) -> bool {
    let health = verify_json(root, &["--health", "--json"]);
    health["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .any(|tool| tool["name"] == "python")
}

fn write(root: &Path, path: &str, body: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("parent")).expect("dirs");
    fs::write(full, body).expect("write");
}

fn write_rules(root: &Path, global: &[&str]) {
    write(
        root,
        ".ledgerful/rules.toml",
        &format!(
            "[global]\nmode = \"analyze\"\nrequired_verifications = {global:?}\n\n\
             [[overrides]]\npattern = \"api/**\"\nrequired_verifications = [\"{API}\"]\n\n\
             [[overrides]]\npattern = \"docs/**\"\nrequired_verifications = [\"{DOCS}\"]\n"
        ),
    );
}

/// A committed repository with one path rule for `api/**` and one for `docs/**`.
fn repo() -> (TempDir, PathBuf) {
    let tmp = tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".gitignore", ".ledgerful/\n");
    write(&root, "api/a.py", "A = 1\n");
    write(&root, "docs/x.md", "one\n");
    git_add_and_commit_no_verify(&root, "init");
    let init = ledgerful(&root, &["init"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    write_rules(&root, &[]);
    // `init` may leave nothing to commit.
    git_cmd(&root, &["add", "-A"]);
    git_cmd(
        &root,
        &[
            "commit",
            "--allow-empty",
            "--no-verify",
            "-m",
            "ledgerful init",
        ],
    );
    (tmp, root)
}

fn save_report(root: &Path) {
    let scan = ledgerful(root, &["scan", "--impact"]);
    assert!(
        scan.status.success(),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
    assert!(root.join(".ledgerful/reports/latest-impact.json").exists());
}

#[test]
#[allow(non_snake_case)]
fn cli_verify_path_rules_apply_without_a_saved_report__slow() {
    let (_tmp, root) = repo();
    write(&root, "api/a.py", "A = 2\n");

    let value = verify_json(&root, &FULL_DRY_JSON);
    assert_eq!(commands(&value), [API], "{value}");
    assert!(value.get("fallbackReason").is_none(), "{value}");

    assert!(health_wants_python(&root));
}

#[test]
#[allow(non_snake_case)]
fn cli_verify_path_rules_ignore_a_report_of_an_older_change__slow() {
    let (_tmp, root) = repo();
    write(&root, "api/a.py", "A = 2\n");
    save_report(&root);
    let same = verify_json(&root, &FULL_DRY_JSON);
    assert_eq!(commands(&same), [API], "{same}");

    write(&root, "api/a.py", "A = 1\n");
    write(&root, "docs/x.md", "two\n");
    let value = verify_json(&root, &FULL_DRY_JSON);
    assert_eq!(commands(&value), [DOCS], "{value}");
}

#[test]
#[allow(non_snake_case)]
fn cli_verify_path_rules_clean_tree_uses_a_report_of_its_commit_only__slow() {
    let (_tmp, root) = repo();
    let without = verify_json(&root, &FULL_DRY_JSON);
    assert!(
        !commands(&without)
            .iter()
            .any(|command| command == API || command == DOCS),
        "{without}"
    );
    assert!(!health_wants_python(&root));

    write(&root, "api/a.py", "A = 2\n");
    save_report(&root);
    git_add_and_commit_no_verify(&root, "api");
    let old = verify_json(&root, &FULL_DRY_JSON);
    assert_eq!(commands(&old), commands(&without), "{old}");
    assert!(!health_wants_python(&root));

    // The report of a branch describes the commit that is checked out.
    let scan = ledgerful(&root, &["scan", "--impact", "--base-ref", "HEAD~1"]);
    assert!(
        scan.status.success(),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
    let branch = verify_json(&root, &FULL_DRY_JSON);
    assert_eq!(commands(&branch), [API], "{branch}");
    assert!(health_wants_python(&root));
}

#[test]
#[allow(non_snake_case)]
fn cli_verify_path_rules_run_beside_global_commands__slow() {
    let (_tmp, root) = repo();
    write_rules(&root, &[GLOBAL]);
    write(&root, "api/a.py", "A = 2\n");

    let value = verify_json(&root, &FULL_DRY_JSON);
    assert_eq!(commands(&value), [API, GLOBAL], "{value}");
}

#[test]
#[allow(non_snake_case)]
fn cli_verify_path_rules_say_when_the_change_cannot_be_read__slow() {
    let (_tmp, root) = repo();
    write_rules(&root, &[GLOBAL]);
    write(&root, "api/a.py", "A = 2\n");
    save_report(&root);
    // Git still finds the repository, but not what changed.
    fs::write(root.join(".git/index"), "garbage").expect("damage the index");

    let value = verify_json(&root, &FULL_DRY_JSON);
    assert_eq!(commands(&value), [GLOBAL], "{value}");
    assert!(
        value["fallbackReason"]
            .as_str()
            .is_some_and(|reason| reason.contains(NOT_APPLIED)),
        "{value}"
    );

    let human = ledgerful(&root, &["verify", "--scope", "full", "--dry-run"]);
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains(NOT_APPLIED), "{stdout}");
}
