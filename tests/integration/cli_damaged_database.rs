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
        git_add_and_commit(&root, "initial");
        let db = root.join(".ledgerful/state/ledger.db");
        let project = Self { tmp, root, db };
        for args in [&["init"][..], &["index"]] {
            let (code, stderr) = project.run(args);
            assert_eq!(code, 0, "{stderr}");
            assert!(!stderr.contains("was empty"), "{stderr}");
        }
        assert!(project.db.is_file());
        project
    }

    fn run_in(&self, dir: &Path, args: &[&str]) -> (i32, String) {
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
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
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
