//! 0863: `package.Function()` of Go goes to the function of that package.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const GO_MOD: &str = "module ex.com/shop\n\ngo 1.22\n";
const PAY: &str = "package api\n\nfunc Checkout() {}\n";
const MAIN: &str = r#"package main

import (
	"net/http"

	"ex.com/shop/api"
)

var last = api.Total()

func pay(w http.ResponseWriter, r *http.Request) {
	api.Checkout()
}

func main() {
	http.HandleFunc("/pay", pay)
}
"#;
const TOTAL: &str = "package api\n\nfunc Total() int { return 0 }\n";
const LINK: &str = "main.go:pay -> api/pay.go:Checkout";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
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

fn project() -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    write(&root, "go.mod", GO_MOD);
    write(&root, "api/pay.go", PAY);
    write(&root, "api/total.go", TOTAL);
    write(&root, "main.go", MAIN);
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

fn rows(root: &Path, sql: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn.prepare(sql).unwrap();
    let mut rows: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows.sort();
    rows
}

fn links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                || g.file_path || ':' || c.qualified_name \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = e.callee_file_id \
         WHERE c.symbol_name IN ('Checkout', 'Total')",
    )
}

/// The calls outside every function.
fn uses(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT f.file_path || ' -> ' || c.qualified_name FROM file_uses u \
         JOIN project_files f ON f.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id",
    )
}

#[test]
#[allow(non_snake_case)]
fn a_package_call_links_its_function__slow() {
    let (_tmp, root) = project();
    assert_eq!(links(&root), [LINK]);
    assert_eq!(uses(&root), ["main.go -> Total"]);
    let callers = ledgerful(&root, &["ask", "who calls Checkout"]);
    assert!(
        !callers.contains("No structural results found"),
        "{callers}"
    );
    assert!(callers.contains("pay"), "{callers}");

    write(
        &root,
        "api/pay.go",
        "package api\n\nfunc Checkout() { println() }\n",
    );
    let context = json(&root, &["change-context", "--json"]);
    let read: Vec<&str> = context["readSet"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["path"].as_str())
        .collect();
    assert!(read.contains(&"main.go"), "{context}");
    let endpoints = json(&root, &["endpoints", "--changed", "--json"]);
    assert_eq!(endpoints["results"][0]["path"], "/pay", "{endpoints}");

    // Removed: with the index of before the change, and with a newer one.
    write(&root, "api/pay.go", "package api\n\nfunc Other() {}\n");
    for pass in ["old index", "new index"] {
        let endpoints = json(&root, &["endpoints", "--changed", "--json"]);
        assert_eq!(
            endpoints["results"][0]["path"], "/pay",
            "{pass}: {endpoints}"
        );
        ledgerful(&root, &["index", "--incremental"]);
    }
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_follows_a_package_call__slow() {
    let (_tmp, root) = project();
    let check = |path: &str, content: &str, expected: &[&str]| {
        write(&root, path, content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {path}: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {path}: {content}");
    };
    // Only the caller.
    check("main.go", &MAIN.replace("api.Checkout()", ""), &[]);
    check("main.go", MAIN, &[LINK]);
    // Only the file of the callee, also its package clause.
    check("api/pay.go", "package api\n", &[]);
    check("api/pay.go", PAY, &[LINK]);
    check("api/pay.go", "package other\n\nfunc Checkout() {}\n", &[]);
    check("api/pay.go", PAY, &[LINK]);
    // Only go.mod.
    check("go.mod", "module ex.com/moved\n\ngo 1.22\n", &[]);
    check("go.mod", GO_MOD, &[LINK]);
}
