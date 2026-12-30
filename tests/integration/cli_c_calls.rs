//! 0868: a call of C or C++ goes to the definition, not to the declaration in
//! the header.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const HEADER: &str = "int add(int a);\nint sub(int a);\n";
const ADD: &str = "#include \"ops.h\"\nint add(int a) { return a; }\n";
const SUB: &str = "#include \"ops.h\"\nint sub(int a) { return -a; }\n";
const RUN: &str = "#include \"ops.h\"\nint run(void) { return add(1); }\n";
const OTHER: &str = "#include \"ops.h\"\nint other(void) { return sub(1); }\n";

fn write(root: &Path, path: &str, content: &str) {
    fs::write(root.join(path), content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn json(root: &Path, args: &[&str]) -> Value {
    let stdout = ledgerful(root, args);
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {stdout}"))
}

fn project(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

fn links(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT f.file_path || ':' || s.symbol_name || ' -> ' \
                    || IFNULL(g.file_path || ':' || c.symbol_name, e.resolution_status) \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = e.caller_file_id \
             LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
             LEFT JOIN project_files g ON g.id = e.callee_file_id",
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
fn a_call_follows_its_definition_as_it_moves__slow() {
    let (_tmp, root) = project(&[("ops.h", HEADER), ("add.c", ADD), ("run.c", RUN)]);
    assert_eq!(links(&root), ["run.c:run -> add.c:add"]);

    let check = |expected: &str| {
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), [expected], "incremental");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), [expected], "full");
    };
    // The definition moves to another file, goes, and comes back.
    fs::remove_file(root.join("add.c")).unwrap();
    write(&root, "moved.c", ADD);
    check("run.c:run -> moved.c:add");
    fs::remove_file(root.join("moved.c")).unwrap();
    check("run.c:run -> ops.h:add");
    write(&root, "add.c", ADD);
    check("run.c:run -> add.c:add");
}

#[test]
#[allow(non_snake_case)]
fn a_change_of_the_declaration_alone_shows_the_callers__slow() {
    let (_tmp, root) = project(&[
        ("ops.h", HEADER),
        ("add.c", ADD),
        ("sub.c", SUB),
        ("run.c", RUN),
        ("other.c", OTHER),
    ]);
    write(
        &root,
        "ops.h",
        &HEADER.replace("add(int a)", "add(int value)"),
    );
    let packet = json(&root, &["scan", "--impact", "--json"]);
    let callers: Vec<&str> = packet["blastRadius"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|edge| edge["fromFile"].as_str())
        .collect();
    // The declaration of `sub` is as before.
    assert_eq!(callers, ["run.c"], "{packet}");
    let coupled = packet["structuralCouplings"].to_string();
    assert!(coupled.contains("run.c"), "{packet}");
}

#[test]
#[allow(non_snake_case)]
fn a_declaration_of_a_used_function_is_not_dead__slow() {
    let (_tmp, root) = project(&[
        ("ops.h", HEADER),
        ("add.c", ADD),
        ("sub.c", SUB),
        (
            "main.c",
            "#include \"ops.h\"\nint main(void) { return add(1); }\n",
        ),
    ]);
    let report = json(
        &root,
        &["dead-code", "--json", "--threshold", "0", "--limit", "50"],
    );
    let in_header: Vec<&str> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| {
            finding["filePath"]
                .as_str()
                .is_some_and(|path| path.ends_with("ops.h"))
        })
        .filter_map(|finding| finding["symbolName"].as_str())
        .collect();
    // Nothing calls `sub`: its declaration is listed as before.
    assert_eq!(in_header, ["sub"], "{report}");
}

#[test]
#[allow(non_snake_case)]
fn an_index_without_the_marks_reads_c_files_again__slow() {
    let (_tmp, root) = project(&[("ops.h", HEADER), ("add.c", ADD), ("run.c", RUN)]);
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    conn.execute_batch(
        "DELETE FROM index_metadata WHERE key = 'c_facts'; \
         UPDATE project_symbols SET metadata = NULL",
    )
    .unwrap();
    ledgerful(&root, &["index", "--incremental"]);
    let declarations: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_symbols WHERE instr(metadata, 'cDeclaration') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    // `add` and `sub` of the header.
    assert_eq!(declarations, 2);
    assert_eq!(links(&root), ["run.c:run -> add.c:add"]);
}
