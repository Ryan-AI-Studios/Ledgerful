//! 0874: a check says what it did not do.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_env, setup_git_repo};

const NO_PLANNER: &str = "this project is none of these";
const DAMAGE_ADVICE: &str = "The project database is damaged";
const NEWER_DATABASE: &str = "This project's database was upgraded";

fn run_env(root: &Path, args: &[&str], extra: &[(&str, &str)]) -> (String, String, i32) {
    let home = root
        .parent()
        .expect("nested repo root")
        .display()
        .to_string();
    let mut env = vec![
        ("LEDGERFUL_NON_INTERACTIVE", "1"),
        ("HOME", home.as_str()),
        ("USERPROFILE", home.as_str()),
    ];
    env.extend_from_slice(extra);
    run_cli_env(root, args, &env)
}

fn run(root: &Path, args: &[&str]) -> (String, String, i32) {
    run_env(root, args, &[])
}

/// A committed project of `files`, initialised by the program.
fn project(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    for (path, content) in files {
        write(&root, path, content);
    }
    write(&root, ".gitignore", ".ledgerful/\n");
    git_add_and_commit(&root, "init");
    let (stdout, stderr, code) = run(&root, &["init"]);
    assert_eq!(code, 0, "init failed: {stdout}\n{stderr}");
    (tmp, root)
}

fn write(root: &Path, path: &str, content: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("parent")).expect("create parent");
    fs::write(full, content).expect("write file");
}

fn fast(root: &Path) -> (String, String, i32) {
    run(root, &["verify", "--scope", "fast"])
}

fn assert_refused(root: &Path, what: &str) {
    let (stdout, stderr, code) = fast(root);
    assert_eq!(code, 1, "{what}: stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains(NO_PLANNER), "{what}: {stdout}");
}

fn assert_passes(root: &Path, what: &str) -> String {
    let (stdout, stderr, code) = fast(root);
    assert_eq!(code, 0, "{what}: stdout={stdout}\nstderr={stderr}");
    stdout
}

#[test]
#[allow(non_snake_case)]
fn ruby_project_refuses_a_change_it_cannot_judge__slow() {
    let (_tmp, root) = project(&[("app.rb", "puts 1\n"), ("README.md", "a\n")]);
    assert_passes(&root, "no change");

    write(&root, "app.rb", "puts 2\n");
    assert_refused(&root, "edited");
    // A document beside it does not hide it.
    write(&root, "README.md", "b\n");
    assert_refused(&root, "edited beside a document");
    // The hooks of `init` would run at a commit, so the files are put back.
    write(&root, "app.rb", "puts 1\n");
    write(&root, "README.md", "a\n");
    assert_passes(&root, "put back");

    write(&root, "lib.php", "<?php\n");
    assert_refused(&root, "untracked");
    fs::remove_file(root.join("lib.php")).expect("remove");

    fs::remove_file(root.join("app.rb")).expect("remove");
    assert_refused(&root, "deleted");
    write(&root, "app.rb", "puts 1\n");

    // A rename removes the source, also where the new name is a document.
    git_mv(&root, "app.rb", "notes.txt");
    assert_refused(&root, "renamed to a document");
    git_mv(&root, "notes.txt", "app.rb");
    git_mv(&root, "README.md", "GUIDE.md");
    assert_passes(&root, "control: a renamed document");
}

fn git_mv(root: &Path, from: &str, to: &str) {
    let status = std::process::Command::new("git")
        .current_dir(root)
        .args(["mv", from, to])
        .status()
        .expect("git mv");
    assert!(status.success(), "git mv {from} {to}");
}

/// Python and Node together have no planner. Documents and images of every kind
/// pass there too, alone and beside each other.
#[test]
#[allow(non_snake_case)]
fn documents_together_pass_in_a_project_of_two_languages__slow() {
    let (_tmp, root) = project(&[
        ("pyproject.toml", "[project]\nname = \"p\"\n"),
        ("package.json", "{\"name\":\"p\",\"version\":\"1.0.0\"}\n"),
        ("a.py", "x = 1\n"),
        ("README.md", "a\n"),
    ]);
    write(&root, "README.md", "b\n");
    write(&root, "logo.png", "a\n");
    write(&root, "docs/guide.md", "a\n");
    assert_passes(&root, "documents only");
    write(&root, "a.py", "x = 2\n");
    assert_refused(&root, "a source beside them");
}

#[test]
#[allow(non_snake_case)]
fn documents_images_and_gitignore_pass_without_a_planner__slow() {
    let (_tmp, root) = project(&[("app.rb", "puts 1\n")]);
    for (path, content) in [
        ("README.md", "a\n"),
        ("notes.txt", "a\n"),
        ("logo.png", "a\n"),
        ("sub/.gitignore", "x\n"),
    ] {
        write(&root, path, content);
        assert_passes(&root, path);
        fs::remove_file(root.join(path)).expect("remove");
    }
}

#[test]
#[allow(non_snake_case)]
fn a_rust_run_names_the_file_it_did_not_examine__slow() {
    // Crates below the root only: a planner, and no step to run here.
    let (_tmp, root) = project(&[
        (
            "sub/Cargo.toml",
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("sub/src/lib.rs", "pub fn a() {}\n"),
        ("app.rb", "puts 1\n"),
        ("README.md", "a\n"),
    ]);

    write(&root, "app.rb", "puts 2\n");
    let stdout = assert_passes(&root, "rust project");
    assert!(stdout.contains("Not examined: app.rb"), "{stdout}");
    let (json, stderr, code) = run(&root, &["verify", "--scope", "fast", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    let value: serde_json::Value = serde_json::from_str(&json).expect("json");
    assert_eq!(value["notExaminedCount"], 1, "{json}");
    assert_eq!(
        value["notExaminedPaths"],
        serde_json::json!(["app.rb"]),
        "{json}"
    );

    write(&root, "app.rb", "puts 1\n");
    // A folder of documents makes no script or setting a document.
    for path in ["docs/x.mts", "docs/conf.py", "docs/conf.yml"] {
        write(&root, path, "a = 1\n");
        let stdout = assert_passes(&root, path);
        assert!(
            stdout.contains(&format!("Not examined: {path}")),
            "{stdout}"
        );
        fs::remove_file(root.join(path)).expect("remove");
    }

    write(&root, "README.md", "b\n");
    let stdout = assert_passes(&root, "document only");
    assert!(!stdout.contains("Not examined"), "{stdout}");
}

fn ledger_db(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .expect("open ledger.db")
}

#[test]
#[allow(non_snake_case)]
fn ledger_status_advises_on_a_missing_table__slow() {
    let (_tmp, root) = project(&[("a.txt", "a\n")]);
    ledger_db(&root)
        .execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE transactions")
        .expect("drop table");

    let forms: [&[&str]; 6] = [
        &[],
        &["--compact"],
        &["--json"],
        &["--all"],
        &["--entity", "a.txt"],
        &["--compact", "--exit-code", "--verify-signatures"],
    ];
    for form in forms {
        let mut args = vec!["ledger", "status"];
        args.extend_from_slice(form);
        let (stdout, stderr, code) = run(&root, &args);
        assert_eq!(code, 1, "{form:?}: {stdout}\n{stderr}");
        assert!(stderr.contains("no such table"), "{form:?}: {stderr}");
        assert!(stderr.contains(DAMAGE_ADVICE), "{form:?}: {stderr}");
    }

    // Under the ledger gate hook the code says that this is not pending work.
    let (_, stderr, code) = run_env(
        &root,
        &["ledger", "status", "--compact", "--exit-code"],
        &[("LEDGERFUL_LEDGER_GATE", "1")],
    );
    assert_eq!(code, 3, "{stderr}");

    let (stdout, stderr, code) = run(&root, &["change-context", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains(DAMAGE_ADVICE), "{stdout}");

    // Another schema version keeps its own message.
    ledger_db(&root)
        .pragma_update(None, "user_version", 100_000)
        .expect("raise version");
    let (_, stderr, code) = run(&root, &["ledger", "status", "--compact"]);
    assert_eq!(code, 1, "{stderr}");
    assert!(!stderr.contains(DAMAGE_ADVICE), "{stderr}");
    // 0876: a newer one is said to be newer, with the same codes.
    assert!(stderr.contains("no such table"), "{stderr}");
    assert!(stderr.contains(NEWER_DATABASE), "{stderr}");
    let (_, stderr, code) = run_env(
        &root,
        &["ledger", "status", "--compact", "--exit-code"],
        &[("LEDGERFUL_LEDGER_GATE", "1")],
    );
    assert_eq!(code, 3, "{stderr}");
    let (stdout, stderr, code) = run(&root, &["change-context", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains(NEWER_DATABASE), "{stdout}");
    assert!(!stdout.contains(DAMAGE_ADVICE), "{stdout}");
}

#[test]
#[allow(non_snake_case)]
fn pending_work_keeps_exit_1_under_the_ledger_gate__slow() {
    let (_tmp, root) = project(&[("a.txt", "a\n")]);
    let (stdout, stderr, code) = run(&root, &["gate", "mode", "enforce"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let (stdout, stderr, code) = run(
        &root,
        &[
            "ledger",
            "start",
            "a.txt",
            "--category",
            "FEATURE",
            "--message",
            "work",
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");

    let (stdout, stderr, code) = run_env(
        &root,
        &["ledger", "status", "--compact", "--exit-code"],
        &[("LEDGERFUL_LEDGER_GATE", "1")],
    );
    assert_eq!(code, 1, "{stdout}{stderr}");
}
