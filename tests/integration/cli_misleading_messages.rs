//! Messages that told the user something that was not so (0867).

use std::fs;
use std::path::PathBuf;
use std::process::Output;
use tempfile::{TempDir, tempdir};

use crate::common::{git_add_and_commit, isolated_command, nested_repo_root, setup_git_repo};

const JAVA_UNKNOWN: &str = "Callers may be missing for Java:";

struct Project {
    tmp: TempDir,
    root: PathBuf,
}

impl Project {
    /// `files` in one commit, then `init`.
    fn new(files: &[(&str, &str)]) -> Self {
        let tmp = tempdir().unwrap();
        let root = nested_repo_root(tmp.path());
        setup_git_repo(&root);
        let project = Self { tmp, root };
        for (path, content) in files {
            project.write(path, content);
        }
        git_add_and_commit(&project.root, "initial");
        project.ok(&["init"]);
        project
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = isolated_command(
            env!("CARGO_BIN_EXE_ledgerful"),
            &self.tmp.path().join("home"),
        );
        command
            .args(args)
            .current_dir(&self.root)
            .env_remove("RUST_LOG")
            .env_remove("LEDGERFUL_STRICT_OBSERVE_SIGNAL")
            .env("LEDGERFUL_NON_INTERACTIVE", "1")
            .env("LEDGERFUL_NO_NETWORK", "1");
        command.output().unwrap()
    }

    /// Stdout of a run that must succeed.
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {}", told(&output));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }
}

/// Stdout and stderr of a run.
fn told(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const SCRIPT: &[(&str, &str)] = &[
    ("src/a.js", "export function load(x){ return x + 1; }\n"),
    ("src/b.js", "export function run(){ return 1; }\n"),
];

#[test]
fn change_context_gives_the_advice_for_a_damaged_database() {
    let project = Project::new(SCRIPT);
    let state = project.root.join(".ledgerful").join("state");
    for companion in ["ledger.db-wal", "ledger.db-shm"] {
        let _ = fs::remove_file(state.join(companion));
    }
    fs::write(state.join("ledger.db"), [0u8; 4096]).unwrap();

    let packet = project.json(&["change-context", "--json"]);
    assert_eq!(packet["status"], "not_ready", "{packet}");
    let actions = packet["nextActions"].as_array().unwrap();
    assert_eq!(actions.len(), 1, "{packet}");
    let advice = actions[0].as_str().unwrap();
    assert!(
        advice.starts_with("The project database is damaged:"),
        "{advice}"
    );
    let text = project.ok(&["change-context"]);
    assert!(text.contains("The project database is damaged:"), "{text}");
    assert!(!text.contains("ledgerful init"), "{text}");
}

#[test]
fn the_observe_warning_says_what_closes_open_transactions() {
    let project = Project::new(SCRIPT);
    let status = ["ledger", "status", "--compact", "--exit-code"];
    let start = |entity: &str| {
        project.ok(&[
            "ledger",
            "start",
            entity,
            "--category",
            "FEATURE",
            "-m",
            "work",
        ]);
    };

    start("src/a.js");
    let one = told(&project.run(&status));
    assert!(
        one.contains("observe mode would-block (pending=1,"),
        "{one}"
    );
    assert!(one.contains("This warning blocks nothing."), "{one}");
    assert!(one.contains("your next commit records"), "{one}");

    // Strict exits 2, so the hook that asked for it does block.
    let strict = project.run(&[
        "ledger",
        "status",
        "--compact",
        "--exit-code",
        "--strict-observe-signal",
    ]);
    assert_eq!(strict.status.code(), Some(2), "{}", told(&strict));
    assert!(
        !told(&strict).contains("blocks nothing"),
        "{}",
        told(&strict)
    );

    start("src/b.js");
    let two = told(&project.run(&status));
    assert!(
        two.contains("observe mode would-block (pending=2,"),
        "{two}"
    );
    assert!(
        two.contains("your next commit records the open transaction of the same file"),
        "{two}"
    );

    // With this setting the commit hook records nothing.
    project.write(".ledgerful/config.toml", "[intent]\nrequired = \"never\"\n");
    let never = told(&project.run(&status));
    assert!(
        never.contains("Close each open transaction with"),
        "{never}"
    );
    assert!(!never.contains("your next commit"), "{never}");
}

/// Runs the commit-msg and post-commit hooks around a commit of `files`, as Git
/// does, and returns the id that the entry of the commit has.
fn commit_with_hooks(project: &Project, files: &[&str], message: &str) -> String {
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&project.root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {}", told(&output));
    };
    let mut add = vec!["add", "--"];
    add.extend(files);
    git(&add);
    project.write(".git/COMMIT_EDITMSG", message);
    project.ok(&["internal", "hook-commit-msg", ".git/COMMIT_EDITMSG"]);
    let sidecar = project.root.join(".ledgerful/state/pending_hook_tx");
    let sidecar: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(sidecar).unwrap()).unwrap();
    git(&[
        "-c",
        "core.hooksPath=no-hooks",
        "commit",
        "-q",
        "-m",
        message,
    ]);
    project.ok(&["internal", "hook-post-commit"]);
    sidecar["tx_id"].as_str().unwrap().to_string()
}

/// With several open transactions the commit of one of their files was refused.
#[test]
fn a_commit_records_its_own_transaction_out_of_several_open_ones() {
    let project = Project::new(SCRIPT);
    let start = |entity: &str| {
        let started = told(&project.run(&[
            "ledger",
            "start",
            entity,
            "--category",
            "FEATURE",
            "-m",
            "work",
        ]));
        let id = started.split("Transaction started: ").nth(1).unwrap();
        id.split_whitespace().next().unwrap().to_string()
    };
    let (a, b) = (start("src/a.js"), start("src/b.js"));
    let open = || project.ok(&["ledger", "status", "--json"]);

    project.write("src/a.js", "export function load(x){ return x + 2; }\n");
    assert_eq!(
        commit_with_hooks(&project, &["src/a.js"], "feat: change load"),
        a
    );
    let left = open();
    assert!(!left.contains(&a) && left.contains(&b), "{left}");

    // A file of no open transaction gets an entry of its own.
    let c = start("src/c.js");
    project.write("README.md", "text\n");
    let own = commit_with_hooks(&project, &["README.md"], "docs: add a readme");
    assert!(own != b && own != c, "{own}");
    let left = open();
    assert!(left.contains(&b) && left.contains(&c), "{left}");
    assert!(!left.contains(&own), "{left}");

    // A `Ledger:` line that names nothing does not stop the commit either.
    project.write("src/b.js", "export function run(){ return 2; }\n");
    let message = "feat: change run\n\nLedger: 00000000-0000-4000-8000-000000000000\n";
    assert_eq!(commit_with_hooks(&project, &["src/b.js"], message), b);
    assert!(!open().contains(&b), "{b} is recorded");
}

#[test]
fn ask_without_an_embedding_backend_does_not_warn() {
    let project = Project::new(SCRIPT);
    let said = told(&project.run(&["ask", "what changed"]));
    assert!(said.contains("[Evidence]"), "{said}");
    assert!(!said.contains("Semantic context skipped"), "{said}");
}

/// Every language whose calls are indexed, with a call from one file to a
/// function of another, and whether the index follows it. A language that gains
/// this fails here: change `unknown_callers_note` with it. Java is followed
/// only where the type is written (0870), so it keeps its sentence.
#[test]
fn calls_between_files_are_followed_and_only_java_says_what_is_not() {
    type Files = &'static [(&'static str, &'static str)];
    // The first file holds the function that is called.
    let table: [(&str, bool, Files); 6] = [
        (
            "Rust",
            true,
            &[
                ("src/a.rs", "pub fn rs_add() {}\n"),
                ("src/main.rs", "mod a;\nfn main() {\n    a::rs_add();\n}\n"),
                (
                    "Cargo.toml",
                    "[package]\nname = \"d\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                ),
            ],
        ),
        (
            "TypeScript",
            true,
            &[
                ("a.ts", "export function tsAdd(x: number) { return x }\n"),
                (
                    "b.ts",
                    "import {tsAdd} from \"./a\";\nexport function tsMain() { return tsAdd(1) }\n",
                ),
            ],
        ),
        (
            "Python",
            true,
            &[
                ("a.py", "def py_add(a):\n    return a\n"),
                (
                    "b.py",
                    "from a import py_add\ndef py_main():\n    return py_add(1)\n",
                ),
            ],
        ),
        (
            "C",
            true,
            &[
                ("l.c", "int lone(int a){ return a; }\n"),
                ("u.c", "int use_lone(void){ return lone(1); }\n"),
            ],
        ),
        (
            "Go",
            true,
            &[
                ("a.go", "package main\nfunc goAdd() int { return 1 }\n"),
                (
                    "b.go",
                    "package main\nfunc goMain() int { return goAdd() }\n",
                ),
                ("go.mod", "module d\n\ngo 1.22\n"),
            ],
        ),
        (
            "Java",
            true,
            &[
                (
                    "com/x/Util.java",
                    "package com.x;\npublic class Util {\n  public static int twice(int a){ return a*2; }\n  public int thrice(int a){ return a*3; }\n}\n",
                ),
                (
                    "com/x/Main.java",
                    "package com.x;\nimport static com.x.Util.twice;\npublic class Main {\n  void staticCall(){ Util.twice(1); }\n  void bare(){ twice(2); }\n  void inst(){ Util u = new Util(); u.thrice(3); }\n}\n",
                ),
            ],
        ),
    ];

    for (language, followed, files) in table {
        let project = Project::new(files);
        project.ok(&["index", "--analyze-graph"]);
        let database = project.root.join(".ledgerful/state/ledger.db");
        let across: i64 = rusqlite::Connection::open(database)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM structural_edges
                 WHERE resolution_status = 'RESOLVED' AND caller_file_id != callee_file_id",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(across > 0, followed, "{language}: {across} calls");

        let (path, content) = files[0];
        let changed = content.replacen("return ", "return 0 + ", 1);
        let changed = changed.replacen("{}", "{ let _ = 1; }", 1);
        assert_ne!(changed, content, "{language}");
        project.write(path, &changed);
        let packet = project.json(&["change-context", "--json"]);
        let summary = packet["summary"].as_str().unwrap();
        assert_eq!(
            summary.contains(JAVA_UNKNOWN),
            language == "Java",
            "{language}: {summary}"
        );
        if language == "Java" {
            let notes = packet["blast"]["honestyNotes"].to_string();
            assert!(notes.contains(JAVA_UNKNOWN), "{language}: {notes}");
            assert!(!notes.contains("No reverse callers found"), "{notes}");
        }
    }
}

/// A Java class named in full and an imported one are both followed.
#[test]
fn a_java_call_of_another_package_is_followed() {
    let project = Project::new(&[
        (
            "com/x/Util.java",
            "package com.x;\npublic class Util {\n  public static int twice(int a){ return a*2; }\n}\n",
        ),
        (
            "com/y/Main.java",
            "package com.y;\npublic class Main {\n  void full(){ com.x.Util.twice(1); }\n}\n",
        ),
        (
            "com/y/Other.java",
            "package com.y;\nimport com.x.Util;\npublic class Other {\n  void imported(){ Util.twice(1); }\n}\n",
        ),
    ]);
    project.ok(&["index", "--analyze-graph"]);
    let database =
        rusqlite::Connection::open(project.root.join(".ledgerful/state/ledger.db")).unwrap();
    let mut callers: Vec<String> = database
        .prepare(
            "SELECT f.file_path FROM structural_edges e
             JOIN project_files f ON f.id = e.caller_file_id
             WHERE e.resolution_status = 'RESOLVED' AND e.caller_file_id != e.callee_file_id",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    callers.sort();
    assert_eq!(callers, ["com/y/Main.java", "com/y/Other.java"]);
}

#[test]
fn the_post_commit_hook_offers_recovery_only_when_there_is_an_entry() {
    let project = Project::new(SCRIPT);
    project.write(".ledgerful/config.toml", "garbage = [\n");
    let hook = ["internal", "hook-post-commit"];

    let output = project.run(&hook);
    let said = told(&output);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("Post-commit hook skipped:"), "{said}");
    assert!(!said.contains("CRITICAL"), "{said}");
    assert!(!said.contains("recover-orphan"), "{said}");

    project.write(".ledgerful/state/pending_hook_tx", "{}");
    let output = project.run(&hook);
    let said = told(&output);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("post-commit promote failed"), "{said}");
}

#[test]
fn the_collision_help_names_force_only_where_it_works() {
    let project = Project::new(SCRIPT);
    let same = [
        "ledger",
        "start",
        "src/a.js",
        "--category",
        "FEATURE",
        "-m",
        "work",
    ];
    let beside = [
        "ledger",
        "start",
        "src/b.js",
        "--category",
        "FEATURE",
        "-m",
        "work",
    ];
    let forced = |args: &[&str]| {
        let mut args = args.to_vec();
        args.push("--force");
        project.run(&args)
    };
    project.ok(&same);

    let again = told(&project.run(&same));
    assert!(again.contains("--force does not change that"), "{again}");
    assert!(!forced(&same).status.success());

    // A changed file under the open entity stops another start.
    project.write("src/a.js", "export function load(x){ return x + 2; }\n");
    let other = told(&project.run(&beside));
    assert!(other.contains("pass --force"), "{other}");
    assert!(forced(&beside).status.success());
}
