//! 0888: `scan --pr` and `review` name the routes that call what a range
//! changed, as `change-context --base-ref` does.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::tempdir;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

const PRICE: &str = "export function price(items: number) {\n  return items * 2;\n}\n";
const SERVER: &str = r#"import { price } from "./price";
function quote(req, res) {
  res.send(price(1));
}
app.post("/quote", quote);
"#;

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

#[test]
#[allow(non_snake_case)]
fn a_range_names_the_routes_of_the_callers__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "src/price.ts", PRICE);
    write(root, "src/server.ts", SERVER);
    git_add_and_commit(root, "initial");
    write(root, "src/price.ts", &PRICE.replace("* 2", "* 3"));
    git_add_and_commit(root, "change the price");
    let scan = ["scan", "--pr", "HEAD~1...HEAD", "--format", "json"];

    let without = json(root, &scan);
    assert_eq!(
        without["affectedFlows"]["status"], "unavailable",
        "{without}"
    );

    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);
    let context = json(root, &["change-context", "--base-ref", "HEAD~1", "--json"]);
    assert_eq!(context["affectedFlows"]["flowTotal"], 1, "{context}");
    let report = json(root, &scan);
    let flows = &report["affectedFlows"];
    assert_eq!(flows["status"], "available", "{report}");
    assert_eq!(flows["flowCount"], 1, "{report}");
    assert_eq!(flows["flows"][0]["pathPattern"], "/quote", "{report}");
    let review = json(root, &["review", "HEAD~1..HEAD", "--json"]);
    assert!(review.to_string().contains("\"/quote\""), "{review}");
}

fn checkout(root: &Path, revision: &str) {
    let done = Command::new("git")
        .args(["checkout", "-q", revision])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(done.success(), "checkout {revision}");
}

/// Commit B makes `range_file` what the range holds and commit C edits it: at C
/// the range is `incomplete` and names the file, at B it is `available`.
fn assert_read_from_the_range_head_only(before: &[(&str, &str)], range_file: &str, body: &str) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "src/price.ts", PRICE);
    for (path, content) in before {
        write(root, path, content);
    }
    git_add_and_commit(root, "A");
    write(root, range_file, body);
    git_add_and_commit(root, "B");
    write(root, range_file, &body.replace("price(1)", "price(2)"));
    git_add_and_commit(root, "C");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);

    let later = json(
        root,
        &["scan", "--pr", "HEAD~2..HEAD~1", "--format", "json"],
    );
    let flows = &later["affectedFlows"];
    assert_eq!(flows["status"], "incomplete", "{later}");
    let note = format!("Symbols of {range_file} could not be read as the range has them.");
    assert!(
        flows["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str() == Some(note.as_str())),
        "{later}"
    );

    checkout(root, "HEAD~1");
    ledgerful(root, &["index", "--incremental"]);
    let at_head = json(root, &["scan", "--pr", "HEAD~1..HEAD", "--format", "json"]);
    assert_eq!(at_head["affectedFlows"]["status"], "available", "{at_head}");
}

#[test]
#[allow(non_snake_case)]
fn an_added_file_edited_after_the_range_is_incomplete__slow() {
    let route = r#"import { price } from "../price";
function ping(req, res) {
  res.send(price(1));
}
app.get("/ping", ping);
"#;
    assert_read_from_the_range_head_only(&[], "src/routes/new.js", route);
}

#[test]
#[allow(non_snake_case)]
fn a_modified_file_edited_after_the_range_is_incomplete__slow() {
    let route = r#"import { price } from "./price";
function quote(req, res) {
  res.send(price(1));
}
app.post("/quote", quote);
"#;
    let first = route.replace("price(1)", "price(0)");
    assert_read_from_the_range_head_only(
        &[("src/server.ts", first.as_str())],
        "src/server.ts",
        route,
    );
}
