use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use ledgerful::config::model::Config;
use ledgerful::ledger::drift::DriftManager;
use ledgerful::state::storage::StorageManager;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const GATE: &[&str] = &[
    "ledger",
    "status",
    "--compact",
    "--exit-code",
    "--verify-signatures",
];

fn project(init: &[&str]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    for n in 1..=5 {
        fs::write(root.join(format!("src/f{n}.rs")), "pub fn f() {}\n").unwrap();
    }
    git_add_and_commit(&root, "base");
    ok(&root, init);
    (tmp, root)
}

fn ok(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: {stdout}\n{stderr}");
    stdout
}

fn start(root: &Path, entity: &str) {
    ok(
        root,
        &[
            "ledger",
            "start",
            entity,
            "--category",
            "FEATURE",
            "--message",
            "m",
        ],
    );
}

fn drift(root: &Path, files: &[&str]) {
    let db = root.join(".ledgerful").join("state").join("ledger.db");
    let mut storage = StorageManager::init(&db).unwrap();
    {
        let mut manager = DriftManager::new(
            storage.get_connection_mut(),
            root.to_path_buf(),
            Config::default(),
        );
        for file in files {
            manager.process_event(file).unwrap();
        }
    }
    storage.shutdown().unwrap();
}

/// The `ledgerful ...` commands the gate printed, as argument lists.
fn commands(stderr: &str) -> Vec<Vec<String>> {
    stderr
        .lines()
        .filter(|line| line.starts_with("[Ledgerful]"))
        .filter_map(|line| line.split_once("ledgerful ledger "))
        .filter(|(_, rest)| rest.contains('"'))
        .map(|(_, rest)| {
            std::iter::once("ledger")
                .chain(rest.split_whitespace())
                .map(|word| word.trim_matches('"').to_string())
                .collect()
        })
        .collect()
}

fn run_printed(root: &Path, command: &[String]) {
    let args: Vec<&str> = command.iter().map(String::as_str).collect();
    ok(root, &args);
}

#[test]
#[allow(non_snake_case)]
fn gate_names_the_pending_transaction_and_its_command_clears_it__slow() {
    let (_tmp, root) = project(&["init", "--enforce"]);
    let (_, stderr, code) = run_cli_isolated(&root, GATE);
    assert_eq!(code, 0, "{stderr}");
    assert!(!stderr.contains("Pending:"), "{stderr}");

    start(&root, "src/f1.rs");
    let (stdout, stderr, code) = run_cli_isolated(&root, GATE);
    assert_eq!(code, 1, "{stderr}");
    assert!(stdout.contains("1 pending, 0 unaudited drift."), "{stdout}");
    assert!(!stdout.contains("ledger commit"), "{stdout}");
    assert!(
        stderr.contains("[Ledgerful] Pending: src/f1.rs"),
        "{stderr}"
    );
    assert!(!stderr.contains("drift:"), "{stderr}");
    assert!(!stderr.contains("reconcile"), "{stderr}");

    for args in [
        &["ledger", "status", "--compact"][..],
        &["ledger", "status", "--compact", "--exit-code", "--json"][..],
    ] {
        let (_, quiet, _) = run_cli_isolated(&root, args);
        assert!(!quiet.contains("src/f1.rs"), "{args:?}: {quiet}");
    }

    let printed = commands(&stderr);
    assert_eq!(printed.len(), 1, "{stderr}");
    let status = ok(&root, &["ledger", "status", "--json"]);
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(
        status["pendingTxIds"][0],
        printed[0][2].as_str(),
        "{stderr}"
    );
    run_printed(&root, &printed[0]);
    let (_, stderr, code) = run_cli_isolated(&root, GATE);
    assert_eq!(code, 0, "{stderr}");
}

#[test]
#[allow(non_snake_case)]
fn gate_names_drifted_files_and_the_command_settles_them__slow() {
    let (_tmp, root) = project(&["init", "--enforce"]);
    drift(&root, &["src/f1.rs"]);
    let (_, stderr, code) = run_cli_isolated(&root, GATE);
    assert_eq!(code, 1, "{stderr}");
    assert!(
        stderr.contains("[Ledgerful] Unaudited drift: src/f1.rs"),
        "{stderr}"
    );
    assert!(!stderr.contains("Pending:"), "{stderr}");
    assert!(!stderr.contains("more drifted"), "{stderr}");

    let printed = commands(&stderr);
    assert_eq!(printed.len(), 1, "{stderr}");
    run_printed(&root, &printed[0]);
    let (_, stderr, code) = run_cli_isolated(&root, GATE);
    assert_eq!(code, 0, "{stderr}");
}

#[test]
#[allow(non_snake_case)]
fn gate_names_three_of_each_in_observe_mode__slow() {
    let (_tmp, root) = project(&["init"]);
    for n in 1..=4 {
        start(&root, &format!("src/f{n}.rs"));
    }
    let files = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    for file in files {
        fs::write(root.join(file), "note\n").unwrap();
    }
    drift(&root, &files);
    let (_, stderr, code) = run_cli_isolated(&root, GATE);
    assert_eq!(code, 0, "{stderr}");
    let at = |entity: &str| stderr.find(&format!("Pending: {entity}"));
    assert!(at("src/f1.rs") < at("src/f2.rs"), "{stderr}");
    assert!(at("src/f2.rs") < at("src/f3.rs"), "{stderr}");
    assert!(at("src/f1.rs").is_some(), "{stderr}");
    assert!(at("src/f4.rs").is_none(), "{stderr}");
    assert!(stderr.contains("and 1 more pending."), "{stderr}");
    assert_eq!(stderr.matches("Unaudited drift: ").count(), 3, "{stderr}");
    assert!(stderr.contains("and 2 more drifted."), "{stderr}");
    assert!(stderr.contains("observe mode would-block"), "{stderr}");
}
