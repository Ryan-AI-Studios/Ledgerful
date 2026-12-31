//! A damaged project database says what to do (0851).

use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

use crate::common::{
    git_add_and_commit, git_cmd, isolated_command, nested_repo_root, setup_git_repo,
};

const HELP: &str = "help: The project database is damaged: ";
const GRAPH_HELP: &str = "help: The graph store is damaged: ";
const NOT_CHECKED: &str = "pending transactions and drift were not checked";
/// As the commit hook calls it.
const GATE: &[&str] = &[
    "ledger",
    "status",
    "--compact",
    "--exit-code",
    "--verify-signatures",
];

struct Project {
    tmp: TempDir,
    root: PathBuf,
    db: PathBuf,
}

impl Project {
    fn new() -> Self {
        let tmp = tempdir().unwrap();
        let root = nested_repo_root(tmp.path());
        setup_git_repo(&root);
        fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        // So that `init` leaves the tree clean.
        fs::write(root.join(".gitignore"), ".ledgerful/\n").unwrap();
        git_add_and_commit(&root, "initial");
        let db = root.join(".ledgerful/state/ledger.db");
        let project = Self { tmp, root, db };
        for args in [&["init"][..], &["index"]] {
            let (code, stderr) = project.run(args);
            assert_eq!(code, 0, "{stderr}");
            assert!(!stderr.contains("was empty"), "{stderr}");
            assert!(!stderr.contains("was gone"), "{stderr}");
        }
        assert!(project.db.is_file());
        project
    }

    fn run_in(&self, dir: &Path, args: &[&str]) -> (i32, String) {
        let (code, _, stderr) = self.output_in(dir, args);
        (code, stderr)
    }

    /// Exit code, stdout and stderr.
    fn output_in(&self, dir: &Path, args: &[&str]) -> (i32, String, String) {
        let output = isolated_command(
            env!("CARGO_BIN_EXE_ledgerful"),
            &self.tmp.path().join("home"),
        )
        .args(args)
        .current_dir(dir)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    fn stdout(&self, args: &[&str]) -> String {
        let (code, stdout, stderr) = self.output_in(&self.root, args);
        assert_eq!(code, 0, "{args:?}: {stderr}");
        stdout
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_str(&self.stdout(args)).unwrap()
    }

    /// Blank the first page of one table. The rest of the database still opens.
    fn blank_table(&self, table: &str) {
        let (page, size) = {
            let conn = rusqlite::Connection::open(&self.db).unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
            let page: i64 = conn
                .query_row(
                    "SELECT rootpage FROM sqlite_master WHERE name = ?1",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            let size: i64 = conn
                .query_row("PRAGMA page_size", [], |row| row.get(0))
                .unwrap();
            (page as usize, size as usize)
        };
        let mut bytes = fs::read(&self.db).unwrap();
        bytes[(page - 1) * size..page * size].fill(0);
        fs::write(&self.db, bytes).unwrap();
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        self.run_in(&self.root, args)
    }

    fn damage(&self, kind: &str) -> Vec<u8> {
        let good = fs::read(&self.db).unwrap();
        let bytes = match kind {
            "zeros" => vec![0; good.len()],
            "cut" => good[..good.len() / 2].to_vec(),
            "middle" => {
                let mut bytes = good;
                bytes[4096..].fill(0);
                bytes
            }
            _ => Vec::new(),
        };
        fs::write(&self.db, &bytes).unwrap();
        bytes
    }

    /// The first step of the advice: the three files leave the folder.
    fn move_database_away(&self) {
        let kept = self.tmp.path().join("kept");
        fs::create_dir_all(&kept).unwrap();
        for name in ["ledger.db", "ledger.db-wal", "ledger.db-shm"] {
            let from = self.db.with_file_name(name);
            if from.exists() {
                fs::rename(from, kept.join(name)).unwrap();
            }
        }
    }
}

#[rstest::rstest]
#[case("zeros", "file is not a database")]
#[case("cut", "database disk image is malformed")]
#[case("middle", "database disk image is malformed")]
fn a_damaged_database_is_named_with_the_next_step(#[case] kind: &str, #[case] text: &str) {
    let project = Project::new();
    let damaged = project.damage(kind);

    for args in [
        &["ledger", "status", "--compact"][..],
        &["index"],
        &["doctor"],
        &[
            "ledger",
            "start",
            "a.rs",
            "--category",
            "CHORE",
            "--message",
            "x",
        ],
        GATE,
    ] {
        let (code, stderr) = project.run(args);
        assert_eq!(code, 1, "{args:?}: {stderr}");
        assert!(stderr.contains(text), "{args:?}: {stderr}");
        assert!(stderr.contains(HELP), "{args:?}: {stderr}");
        assert!(!stderr.contains(GRAPH_HELP), "{args:?}: {stderr}");
        assert!(stderr.contains("ledger.db\"."), "{args:?}: {stderr}");
        assert!(!stderr.contains("A backup"), "{args:?}: {stderr}");
        assert_eq!(
            stderr.contains(NOT_CHECKED),
            args == GATE,
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(fs::read(&project.db).unwrap(), damaged);
}

#[test]
fn moving_the_files_and_indexing_brings_the_project_back() {
    let project = Project::new();
    project.damage("zeros");
    let (_, stderr) = project.run(GATE);
    assert!(stderr.contains("run `ledgerful index`"), "{stderr}");

    project.move_database_away();
    let (code, stderr) = project.run(&["index"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, stderr) = project.run(GATE);
    assert_eq!(code, 0, "{stderr}");
}

#[test]
fn the_backup_that_is_named_brings_the_project_back() {
    let project = Project::new();
    let backup = project.db.with_file_name("ledger.db.1.bak");
    fs::copy(&project.db, &backup).unwrap();
    project.damage("cut");
    let (_, stderr) = project.run(GATE);
    assert!(stderr.contains("A backup lies beside it: "), "{stderr}");
    assert!(stderr.contains("ledger.db.1.bak\""), "{stderr}");

    project.move_database_away();
    fs::copy(&backup, &project.db).unwrap();
    let (code, stderr) = project.run(GATE);
    assert_eq!(code, 0, "{stderr}");
}

#[test]
fn an_empty_database_says_that_earlier_records_are_not_in_the_new_one() {
    for args in [&["ledger", "status", "--compact"][..], &["index"], GATE] {
        let project = Project::new();
        project.damage("empty");
        let (code, stderr) = project.run(args);
        assert_eq!(code, 0, "{args:?}: {stderr}");
        assert_eq!(
            stderr.matches("database file was empty").count(),
            1,
            "{args:?}: {stderr}"
        );
        assert!(!stderr.contains("auto-migrated"), "{args:?}: {stderr}");

        let (_, stderr) = project.run(args);
        assert!(!stderr.contains("was empty"), "{args:?}: {stderr}");
    }
}

#[rstest::rstest]
#[case("zeros", "file is not a database")]
#[case("cut", "database disk image is malformed")]
fn a_damaged_graph_store_is_named_and_its_steps_bring_it_back(
    #[case] kind: &str,
    #[case] text: &str,
) {
    let project = Project::new();
    let graph = project.db.with_file_name("ledger.cozo");
    let good = fs::read(&graph).unwrap();
    let damaged = match kind {
        "zeros" => vec![0; good.len()],
        _ => good[..good.len() / 2].to_vec(),
    };
    fs::write(&graph, &damaged).unwrap();

    for args in [&["index"][..], &["scan", "--impact"], &["doctor"], GATE] {
        let (code, stderr) = project.run(args);
        assert_eq!(code, 1, "{args:?}: {stderr}");
        assert!(stderr.contains(text), "{args:?}: {stderr}");
        assert!(stderr.contains(GRAPH_HELP), "{args:?}: {stderr}");
        assert!(stderr.contains("ledger.cozo\"."), "{args:?}: {stderr}");
        assert!(!stderr.contains(HELP), "{args:?}: {stderr}");
        assert_eq!(
            stderr.contains(NOT_CHECKED),
            args == GATE,
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(fs::read(&graph).unwrap(), damaged);

    // The steps of the advice. This project never used semantic search.
    let kept = project.tmp.path().join("kept");
    fs::create_dir_all(&kept).unwrap();
    for entry in fs::read_dir(graph.parent().unwrap()).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("ledger.cozo")
        {
            fs::rename(entry.path(), kept.join(entry.file_name())).unwrap();
        }
    }
    let (code, stderr) = project.run(&["index", "--analyze-graph"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(graph.is_file());
    for args in [&["index"][..], GATE] {
        let (code, stderr) = project.run(args);
        assert_eq!(code, 0, "{args:?}: {stderr}");
    }
}

#[test]
fn with_both_damaged_the_database_is_named_first() {
    let project = Project::new();
    project.damage("zeros");
    fs::write(project.db.with_file_name("ledger.cozo"), [0; 4096]).unwrap();

    let (code, stderr) = project.run(&["index"]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains(HELP), "{stderr}");
    assert!(!stderr.contains(GRAPH_HELP), "{stderr}");
}

#[test]
fn another_error_with_a_sound_database_gets_no_such_advice() {
    let project = Project::new();
    let (code, stderr) = project.run(&[
        "ledger",
        "commit",
        "nope",
        "--summary",
        "s",
        "--reason",
        "r",
    ]);
    assert_ne!(code, 0, "{stderr}");
    assert!(!stderr.contains(HELP), "{stderr}");
    assert!(!stderr.contains(GRAPH_HELP), "{stderr}");
    assert!(!stderr.contains(NOT_CHECKED), "{stderr}");
}

#[test]
fn a_linked_worktree_names_the_database_of_the_main_checkout() {
    let project = Project::new();
    let linked = project.tmp.path().join("linked");
    git_cmd(
        &project.root,
        &["worktree", "add", "-b", "other", linked.to_str().unwrap()],
    );
    project.damage("zeros");

    let (code, stderr) = project.run_in(&linked, &["ledger", "status", "--compact"]);
    assert_eq!(code, 1, "{stderr}");
    let help = stderr.lines().find(|line| line.starts_with(HELP));
    assert!(
        help.is_some_and(|line| line.contains("repo") && !line.contains("linked")),
        "{stderr}"
    );
}

#[test]
fn open_transactions_that_cannot_be_read_are_unknown_and_not_none() {
    let project = Project::new();
    let (code, stderr) = project.run(&[
        "ledger",
        "start",
        "a.rs",
        "--category",
        "CHORE",
        "--message",
        "x",
    ]);
    assert_eq!(code, 0, "{stderr}");
    // A saved good result of `doctor`.
    fs::write(
        project.db.with_file_name("doctor-results.json"),
        r#"{"readyForPublish":true,"block":0,"warn":0,"info":0}"#,
    )
    .unwrap();

    let healthy = project.json(&["change-context", "--json"]);
    assert_eq!(healthy["status"], "ready", "{healthy}");
    assert_eq!(healthy["ledger"]["pendingCount"], 1, "{healthy}");
    assert_eq!(healthy["doctor"]["status"], "ok", "{healthy}");
    assert_eq!(healthy["doctor"]["readyForPublish"], true, "{healthy}");
    let session = project.json(&["session", "--json"]);
    assert_eq!(session["ledger"]["pendingCount"], 1, "{session}");
    assert_eq!(session["doctor"]["readyForPublish"], true, "{session}");

    project.blank_table("transactions");

    let packet = project.json(&["change-context", "--json"]);
    assert_eq!(packet["status"], "not_ready", "{packet}");
    assert!(packet["ledger"]["pendingCount"].is_null(), "{packet}");
    assert!(
        packet["summary"]
            .as_str()
            .unwrap()
            .contains("the open transactions could not be read"),
        "{packet}"
    );
    assert_eq!(packet["doctor"]["status"], "stale", "{packet}");
    assert_eq!(packet["doctor"]["readyForPublish"], false, "{packet}");
    let warnings = packet["analysisWarnings"].to_string();
    assert!(warnings.contains("ledger pending read failed"), "{packet}");
    let advice = packet["nextActions"][0].as_str().unwrap();
    assert!(
        advice.starts_with("The project database is damaged:"),
        "{packet}"
    );
    let text = project.stdout(&["change-context"]);
    assert!(
        text.contains("ledger:           the open transactions could not be read"),
        "{text}"
    );
    assert!(!text.contains("pendingCount"), "{text}");

    let session = project.json(&["session", "--json"]);
    assert!(session["ledger"]["pendingCount"].is_null(), "{session}");
    assert_eq!(session["doctor"]["readyForPublish"], false, "{session}");
    assert_eq!(session["changeContext"]["status"], "not_ready", "{session}");
    let text = project.stdout(&["session"]);
    assert!(
        text.contains("ledger: the open transactions could not be read"),
        "{text}"
    );

    // With file changes the packet still shows them.
    fs::write(project.root.join("a.rs"), "fn a() { let _ = 1; }\n").unwrap();
    let packet = project.json(&["change-context", "--json"]);
    assert_eq!(packet["status"], "ready", "{packet}");
    assert!(packet["ledger"]["pendingCount"].is_null(), "{packet}");
    let summary = packet["summary"].as_str().unwrap();
    assert!(
        summary.contains("the open transactions could not be read"),
        "{summary}"
    );
    assert!(!summary.contains("ledger.pending"), "{summary}");
}

#[test]
fn doctor_blocks_on_a_ledger_table_that_cannot_be_read() {
    let project = Project::new();
    let findings = |stdout: &str| {
        let report: serde_json::Value = serde_json::from_str(stdout).unwrap();
        let found = report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|finding| finding["code"] == "ledger-unreadable")
            .cloned();
        (report["readyForPublish"].clone(), found)
    };
    let (_, stdout, _) = project.output_in(&project.root, &["doctor", "--json"]);
    assert_eq!(findings(&stdout).1, None, "{stdout}");

    project.blank_table("transactions");

    let (code, stdout, stderr) = project.output_in(&project.root, &["doctor", "--json"]);
    assert_eq!(code, 1, "{stderr}");
    let (ready, found) = findings(&stdout);
    assert_eq!(ready, false, "{stdout}");
    let found = found.expect("the finding");
    assert_eq!(found["severity"], "block", "{found}");
    assert!(
        found["remediation"]
            .as_str()
            .unwrap()
            .starts_with("The project database is damaged:"),
        "{found}"
    );
}

#[test]
fn a_removed_database_is_said_once() {
    let project = Project::new();
    for name in ["ledger.db", "ledger.db-wal", "ledger.db-shm"] {
        let path = project.db.with_file_name(name);
        if path.exists() {
            fs::remove_file(path).unwrap();
        }
    }
    let (code, stderr) = project.run(&["index"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        stderr.matches("database file was gone").count(),
        1,
        "{stderr}"
    );
    let (code, stderr) = project.run(&["index"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(!stderr.contains("was gone"), "{stderr}");
}

#[test]
fn reset_with_the_ledger_removes_the_graph_store_and_gets_no_notice() {
    let project = Project::new();
    let graph = project.db.with_file_name("ledger.cozo");
    assert!(graph.is_file());

    let plan = project.stdout(&["reset", "--include-ledger", "--dry-run"]);
    assert!(
        plan.lines()
            .any(|line| line.contains("would remove") && line.ends_with("ledger.cozo")),
        "{plan}"
    );
    // Control: without the option the store stays.
    let kept = project.stdout(&["reset"]);
    assert!(
        kept.lines()
            .any(|line| line.starts_with("preserved: ") && line.ends_with("ledger.cozo")),
        "{kept}"
    );
    assert!(graph.is_file());

    project.stdout(&["reset", "--include-ledger", "--yes"]);
    assert!(!project.db.exists());
    assert!(!graph.exists());
    let (code, stderr) = project.run(&["index"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(!stderr.contains("was gone"), "{stderr}");
}

#[test]
fn a_clone_that_shares_only_its_configuration_gets_no_notice() {
    let project = Project::new();
    let clone = project.tmp.path().join("clone");
    fs::create_dir_all(clone.join(".ledgerful")).unwrap();
    setup_git_repo(&clone);
    fs::copy(
        project.root.join(".ledgerful/config.toml"),
        clone.join(".ledgerful/config.toml"),
    )
    .unwrap();

    let (code, stderr) = project.run_in(&clone, &["init"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(!stderr.contains("was gone"), "{stderr}");
    assert!(clone.join(".ledgerful/state/ledger.db").is_file());
}

#[test]
fn damage_in_another_ledger_table_ends_the_saved_good_result() {
    let project = Project::new();
    fs::write(
        project.db.with_file_name("doctor-results.json"),
        r#"{"readyForPublish":true,"block":0,"warn":0,"info":0}"#,
    )
    .unwrap();
    let healthy = project.json(&["change-context", "--json"]);
    assert_eq!(healthy["doctor"]["status"], "ok", "{healthy}");
    assert_eq!(healthy["doctor"]["readyForPublish"], true, "{healthy}");
    assert!(
        !healthy["nextActions"].to_string().contains("is damaged"),
        "{healthy}"
    );

    project.blank_table("token_provenance");

    let packet = project.json(&["change-context", "--json"]);
    // The open transactions can still be read.
    assert_eq!(packet["ledger"]["pendingCount"], 0, "{packet}");
    assert_eq!(packet["doctor"]["status"], "stale", "{packet}");
    assert_eq!(packet["doctor"]["readyForPublish"], false, "{packet}");
    let actions = packet["nextActions"].to_string();
    assert!(
        actions.contains("The project database is damaged:"),
        "{packet}"
    );
    assert!(!actions.contains("no structural work"), "{packet}");
    let session = project.json(&["session", "--json"]);
    assert_eq!(session["doctor"]["readyForPublish"], false, "{session}");
}
