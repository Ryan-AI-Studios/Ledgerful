//! A command before `ledgerful init` says what to do (0853).

use std::path::Path;

use tempfile::tempdir;

use crate::common::{git_add_and_commit, git_cmd, run_cli_isolated_env, setup_git_repo};

const NOT_SET_UP: &str = "Ledgerful is not set up in this project";
const ADVICE: &str = "help: Run `ledgerful init` in this project.";

/// The repository is `work`, so that the home made in it is not its state.
fn run(tmp: &Path, args: &[&str]) -> (String, String, i32) {
    run_in(&tmp.join("work"), args)
}

fn run_in(dir: &Path, args: &[&str]) -> (String, String, i32) {
    run_cli_isolated_env(
        dir,
        args,
        &[
            ("LEDGERFUL_NON_INTERACTIVE", "1"),
            ("LEDGERFUL_NO_NETWORK", "1"),
        ],
    )
}

fn new_repo() -> tempfile::TempDir {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("work");
    std::fs::create_dir(&repo).unwrap();
    setup_git_repo(&repo);
    // `run_in` puts the home of the child here.
    std::fs::write(repo.join(".gitignore"), "home/\n").unwrap();
    std::fs::write(repo.join("lib.rs"), "pub fn one() -> u8 {\n    1\n}\n").unwrap();
    git_add_and_commit(&repo, "first");
    tmp
}

fn change_context(tmp: &Path) -> serde_json::Value {
    let (stdout, stderr, _) = run(tmp, &["change-context", "--json"]);
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}{stderr}"))
}

#[test]
fn a_command_before_init_advises_init_and_then_works() {
    let tmp = new_repo();
    let state = tmp.path().join("work/.ledgerful");

    // One command of each opener: `index` writes, `ledger status` reads.
    // `session` puts its own words before the error.
    for args in [
        &["index"][..],
        &["ledger", "status"],
        &["session", "--json"],
    ] {
        let (_, stderr, code) = run(tmp.path(), args);
        assert_eq!(code, 1, "{args:?}: {stderr}");
        assert!(stderr.contains(NOT_SET_UP), "{args:?}: {stderr}");
        assert!(stderr.contains("ledger.db"), "{args:?}: {stderr}");
        assert!(stderr.contains(ADVICE), "{args:?}: {stderr}");
        assert!(!state.exists(), "{args:?} must make nothing");
    }

    let packet = change_context(tmp.path());
    assert_eq!(packet["status"], "not_ready", "{packet}");
    let reason = packet["reason"].as_str().unwrap_or_default();
    assert!(reason.contains(NOT_SET_UP), "{packet}");
    assert!(!reason.contains("not writable"), "{packet}");
    assert_eq!(
        packet["nextActions"][0], "In a writable environment: ledgerful init",
        "{packet}"
    );
    assert!(!state.exists(), "change-context must make nothing");

    let (stdout, stderr, code) = run(tmp.path(), &["init"]);
    assert_eq!(code, 0, "{stdout}{stderr}");

    for args in [&["index"][..], &["ledger", "status"]] {
        let (stdout, stderr, code) = run(tmp.path(), args);
        assert_eq!(code, 0, "{args:?}: {stdout}{stderr}");
    }
    let packet = change_context(tmp.path());
    assert_ne!(packet["status"], "not_ready", "{packet}");
}

#[test]
fn in_a_linked_worktree_init_sets_up_the_shared_store() {
    let tmp = new_repo();
    let main = tmp.path().join("work");
    let linked = tmp.path().join("linked");
    git_cmd(&main, &["worktree", "add", "-b", "side", "../linked"]);

    let (_, stderr, code) = run_in(&linked, &["ledger", "status"]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains(NOT_SET_UP), "{stderr}");
    assert!(stderr.contains(ADVICE), "{stderr}");

    let (stdout, stderr, code) = run_in(&linked, &["init"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let (stdout, stderr, code) = run_in(&linked, &["ledger", "status"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(main.join(".ledgerful/state/ledger.db").exists());
    assert!(!linked.join(".ledgerful").exists());
}

#[test]
fn outside_a_repository_the_advice_is_to_enter_one() {
    let tmp = tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("work")).unwrap();

    for args in [&["ledger", "status"][..], &["session"]] {
        let (_, stderr, code) = run(tmp.path(), args);
        assert_eq!(code, 1, "{args:?}: {stderr}");
        assert!(
            stderr.contains("Could not find a git repository"),
            "{args:?}: {stderr}"
        );
        assert!(
            stderr.contains("help: Change to a folder inside a Git repository"),
            "{args:?}: {stderr}"
        );
    }
}
