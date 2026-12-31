//! 0870: a Java call follows the type that the file writes to its method, in
//! the full index and in the incremental one.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const MAIN: &str = "package a;\nimport b.Tool;\nclass Main extends Base {\n  \
                    void run() {\n    Tool.work();\n    up();\n  }\n}\n";
const BASE: &str = "package a;\nclass Base {\n  void up() {}\n}\n";
const OTHER: &str = "package a;\nclass Other {\n  void up() {}\n}\n";
const TOOL_B: &str = "package b;\npublic class Tool {\n  public static void work() {}\n}\n";
const TOOL_C: &str = "package c;\npublic class Tool {\n  public static void work() {}\n}\n";

fn write(root: &Path, path: &str, content: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
}

fn project() -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in [
        ("src/a/Main.java", MAIN),
        ("src/a/Base.java", BASE),
        ("src/a/Other.java", OTHER),
        ("src/b/Tool.java", TOOL_B),
        ("src/c/Tool.java", TOOL_C),
    ] {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

fn database(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db")).unwrap()
}

/// The calls of `Main.run`, each with its target or status.
fn links(root: &Path) -> Vec<String> {
    let conn = database(root);
    let mut statement = conn
        .prepare(
            "SELECT IFNULL(g.file_path || ':' || c.symbol_name, e.resolution_status) \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
             LEFT JOIN project_files g ON g.id = e.callee_file_id \
             WHERE s.symbol_name = 'run'",
        )
        .unwrap();
    let mut rows: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows.sort();
    rows
}

#[test]
#[allow(non_snake_case)]
fn a_java_call_follows_a_moved_type_an_import_and_a_superclass__slow() {
    let (_tmp, root) = project();
    assert_eq!(links(&root), ["src/a/Base.java:up", "src/b/Tool.java:work"]);

    let check = |expected: [&str; 2]| {
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full");
    };
    // The type moves to another folder.
    fs::remove_file(root.join("src/b/Tool.java")).unwrap();
    write(&root, "lib/b/Tool.java", TOOL_B);
    check(["lib/b/Tool.java:work", "src/a/Base.java:up"]);
    // The import changes.
    write(
        &root,
        "src/a/Main.java",
        &MAIN.replace("import b.Tool;", "import c.Tool;"),
    );
    check(["src/a/Base.java:up", "src/c/Tool.java:work"]);
    // The superclass changes, then lies outside the project.
    write(
        &root,
        "src/a/Main.java",
        &MAIN.replace("extends Base", "extends Other"),
    );
    check(["lib/b/Tool.java:work", "src/a/Other.java:up"]);
    write(
        &root,
        "src/a/Main.java",
        &MAIN.replace("extends Base", "extends out.Lost"),
    );
    check(["UNRESOLVED", "lib/b/Tool.java:work"]);
}

#[test]
#[allow(non_snake_case)]
fn an_index_without_the_java_facts_reads_java_files_again__slow() {
    let (_tmp, root) = project();
    let conn = database(&root);
    conn.execute_batch(
        "DELETE FROM index_metadata WHERE key = 'java_facts'; \
         DELETE FROM file_bindings; \
         UPDATE project_symbols SET metadata = NULL",
    )
    .unwrap();
    ledgerful(&root, &["index", "--incremental"]);
    let types: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_symbols WHERE instr(metadata, '\"java\"') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(types, 5);
    assert_eq!(links(&root), ["src/a/Base.java:up", "src/b/Tool.java:work"]);
}
