use camino::Utf8Path;
use rusqlite::Connection;
use rusqlite_migration::Migrations;
use std::process::Command;
use tempfile::tempdir;

use crate::common::setup_git_repo;

#[test]
fn test_cli_migration_prompt_non_interactive() {
    let tmp = tempdir().unwrap();
    let root = Utf8Path::from_path(tmp.path()).unwrap();
    setup_git_repo(tmp.path());

    let cg_dir = root.join(".ledgerful");
    std::fs::create_dir_all(&cg_dir).unwrap();
    let state_dir = cg_dir.join("state");
    std::fs::create_dir_all(&state_dir).unwrap();

    let db_path = state_dir.join("ledger.db");

    let mut conn = Connection::open(&db_path).unwrap();
    let first_batch = Migrations::new(ledgerful::state::migrations::m1_to_m10::m1_to_m10());
    first_batch.to_latest(&mut conn).unwrap();
    // Drop the connection so the file lock is released
    drop(conn);

    let ledgerful_bin = env!("CARGO_BIN_EXE_ledgerful");

    let output = Command::new(ledgerful_bin)
        .args(["scan", "--impact"])
        .env("NON_INTERACTIVE", "1")
        .current_dir(root)
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stderr.contains("[INFO] Ledgerful database auto-migrated from v10 to v"),
        "Expected auto-migrated notice in stderr, got: {}",
        stderr
    );

    assert!(
        !stdout.contains("Proceed? [Y/n]"),
        "Stdout should not contain interactive prompt"
    );
    assert!(
        !stderr.contains("Proceed? [Y/n]"),
        "Stderr should not contain interactive prompt"
    );
}

/// A repository whose database has schema version 10.
fn older_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempdir().unwrap();
    setup_git_repo(tmp.path());
    let state = tmp.path().join(".ledgerful/state");
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("ledger.db");
    let mut conn = Connection::open(&db).unwrap();
    Migrations::new(ledgerful::state::migrations::m1_to_m10::m1_to_m10())
        .to_latest(&mut conn)
        .unwrap();
    (tmp, db)
}

fn version(db: &std::path::Path) -> usize {
    Connection::open(db)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .unwrap()
        .try_into()
        .unwrap()
}

fn run(root: &std::path::Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(args)
        .env("NON_INTERACTIVE", "1")
        .current_dir(root)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// 0748: a command that only reads used to refuse the older database and
/// upgrade it all the same, so that it worked the second time.
#[rstest::rstest]
#[case(&["ledger", "status", "--compact", "--exit-code", "--verify-signatures"])]
#[case(&["symbols", "--json"])]
#[case(&["hotspots", "--json"])]
fn a_reading_command_upgrades_an_older_database_and_answers(#[case] args: &[&str]) {
    let (tmp, db) = older_repo();
    let current = ledgerful::state::migrations::get_migrations_count();

    // An empty index may be an error of its own; an old schema may not.
    let (first, stderr) = run(tmp.path(), args);
    assert!(first || args[0] != "ledger", "{stderr}");
    assert!(!stderr.contains("Schema mismatch"), "{stderr}");
    assert_eq!(
        stderr
            .matches(&format!("auto-migrated from v10 to v{current}"))
            .count(),
        1,
        "{stderr}"
    );
    assert_eq!(version(&db), current);

    let (second, stderr) = run(tmp.path(), args);
    assert_eq!(second, first, "{stderr}");
    assert!(!stderr.contains("auto-migrated"), "{stderr}");
}

/// 0748: the recorder of command times must not upgrade what a command leaves
/// alone. `--global` never touches the database of the current repository.
#[test]
fn a_command_that_leaves_the_database_alone_does_not_upgrade_it() {
    let (tmp, db) = older_repo();
    for args in [
        &["ledger", "status", "--global", "--json"][..],
        &["reset", "--dry-run"],
    ] {
        let (_, stderr) = run(tmp.path(), args);
        assert_eq!(version(&db), 10, "{args:?}: {stderr}");
    }
}

#[test]
fn a_database_of_a_newer_release_is_named_and_left_alone() {
    let (tmp, db) = older_repo();
    let (ok, stderr) = run(tmp.path(), &["ledger", "status", "--compact"]);
    assert!(ok, "{stderr}");
    let newer = version(&db) + 1;
    Connection::open(&db)
        .unwrap()
        .pragma_update(None, "user_version", newer as i64)
        .unwrap();

    let (ok, stderr) = run(
        tmp.path(),
        &[
            "ledger",
            "start",
            "a.rs",
            "--category",
            "CHORE",
            "--message",
            "x",
        ],
    );
    assert!(!ok);
    assert!(stderr.contains("newer Ledgerful"), "{stderr}");
    assert!(stderr.contains(&newer.to_string()), "{stderr}");
    let help = "help: Update this Ledgerful, or run the newer one. The database is unchanged.";
    assert!(stderr.contains(help), "{stderr}");
    assert!(!stderr.contains("were not checked"), "{stderr}");

    // As the commit hook calls it.
    let gate = [
        "ledger",
        "status",
        "--compact",
        "--exit-code",
        "--verify-signatures",
    ];
    let (ok, stderr) = run(tmp.path(), &gate);
    assert!(!ok);
    assert!(stderr.contains(help), "{stderr}");
    assert!(
        stderr.contains("pending transactions and drift were not checked"),
        "{stderr}"
    );
    assert_eq!(version(&db), newer);
}

#[test]
fn a_failed_command_says_what_to_do() {
    let tmp = tempfile::tempdir().unwrap();
    let (ok, stderr) = run(tmp.path(), &["scan"]);
    assert!(!ok);
    assert!(
        stderr.contains("Failed to discover git repository"),
        "{stderr}"
    );
    assert!(
        stderr.contains("help: Ensure the directory is within a git repository."),
        "{stderr}"
    );
}
