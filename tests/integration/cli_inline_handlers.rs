//! 0857: a route whose handler is written in place is affected by what the
//! handler calls.

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::tempdir;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

const USER: &str = "export function greet(name: string) {\n  return \"hi \" + name;\n}\n\
                    export function other(name: string) {\n  return name;\n}\n";

/// Handlers at the top of the file, one of them wrapped, and a named one.
const SERVER: &str = r#"import { greet, other } from "./user";
const asyncHandler = (handler) => handler;
function named(req, res) {
  res.send(greet("x"));
}
app.get("/inline", (req, res) => res.send(greet("a")));
app.get("/other", (req, res) => res.send(other("a")));
app.get("/named", named);
app.post("/block", async function (req, res) {
  const x = greet("b");
  res.send(x);
});
app.get("/wrap", asyncHandler(async (req, res) => {
  greet("w");
}));
"#;

/// The same inside a function.
const SETUP: &str = r#"import { greet, other } from "./user";
export function setup(app) {
  app.get("/s-inline", (req, res) => res.send(greet("a")));
  app.get("/s-other", (req, res) => res.send(other("a")));
}
"#;

/// The index keeps one name of a function for each file, so the alias has a
/// file of its own.
const ALIAS: &str = r#"import { greet as hi, other } from "./user";
app.get("/alias", (req, res) => res.send(hi("a")));
app.get("/alias-other", (req, res) => res.send(other("a")));
"#;

/// The file uses `greet`, and none of these handlers calls it.
const NOISE: &str = r#"import { greet } from "./user";
export const first = greet("top");
function greetAll() {}
app.get("/string", (req, res) => res.send("greet()"));
app.get("/comment", (req, res) => {
  // greet("a")
  res.end();
});
app.get("/longer", (req, res) => res.send(greetAll()));
app.get("/method", (req, res) => res.send(db.greet("a")));
"#;

const AFFECTED: [&str; 6] = [
    "/alias",
    "/block",
    "/inline",
    "/named",
    "/s-inline",
    "/wrap",
];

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

fn sorted<'a>(rows: &'a Value, key: &str) -> Vec<&'a str> {
    let mut paths: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[key].as_str().unwrap())
        .collect();
    paths.sort_unstable();
    paths
}

#[test]
#[allow(non_snake_case)]
fn an_inline_handler_is_affected_by_what_it_calls__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    write(root, "src/user.ts", USER);
    write(root, "src/server.ts", SERVER);
    write(root, "src/setup.ts", SETUP);
    write(root, "src/alias.ts", ALIAS);
    write(root, "src/noise.ts", NOISE);
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);
    write(root, "src/user.ts", &USER.replace("\"hi \"", "\"hello \""));
    assert_affected(root, "call_expr:");

    // `greet` removed, then renamed: with the index of before the change, and
    // with one that no longer has it.
    let removed = "export function other(name: string) {\n  return name;\n}\n";
    let renamed = USER.replace("greet", "salute");
    for changed in [removed, renamed.as_str()] {
        write(root, "src/user.ts", USER);
        ledgerful(root, &["index", "--incremental"]);
        write(root, "src/user.ts", changed);
        assert_affected(root, "target_removed:");
        ledgerful(root, &["index", "--incremental"]);
        assert_affected(root, "target_removed:");
    }
}

/// 0884: an index from before reads the routes of unchanged scripts again.
#[test]
#[allow(non_snake_case)]
fn an_older_index_reads_the_script_routes_again__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(
        root,
        "src/server.js",
        "const express = require(\"express\");\nconst app = express();\n\
         const users = express.Router();\nfunction list(req, res) {}\n\
         users.get(\"/list\", list);\napp.use(\"/users\", users);\n",
    );
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);

    // Rows as an older reader left them. Their number and time stay, so
    // nothing but the old marker asks for another read.
    rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap()
        .execute_batch(
            "UPDATE api_routes SET path_pattern = '/old', mount_prefix = NULL; \
             UPDATE index_metadata SET value = '15' WHERE key = 'script_facts';",
        )
        .unwrap();
    ledgerful(root, &["index", "--incremental"]);
    let endpoints = json(root, &["endpoints", "--json"]);
    assert_eq!(
        sorted(&endpoints["results"], "path"),
        ["/list"],
        "{endpoints}"
    );
    assert_eq!(
        endpoints["results"][0]["mountPrefix"], "/users",
        "{endpoints}"
    );
}

/// Both surfaces list [`AFFECTED`], so not the routes that call `other`.
fn assert_affected(root: &Path, evidence: &str) {
    let context = json(root, &["change-context", "--json", "--detail", "standard"]);
    let report = &context["affectedFlows"];
    assert_eq!(report["flowTotal"], 6, "{report}");
    assert_eq!(
        sorted(&report["flows"], "pathPattern"),
        AFFECTED,
        "{report}"
    );
    for flow in report["flows"].as_array().unwrap() {
        let kind = if flow["pathPattern"] == "/named" {
            "blast_symbol"
        } else {
            "inline_handler"
        };
        assert_eq!(flow["matchKind"], kind, "{flow}");
        assert!(
            flow["evidence"].as_str().unwrap().starts_with(evidence),
            "{flow}"
        );
    }

    let endpoints = json(root, &["endpoints", "--changed", "--json"]);
    assert_eq!(
        sorted(&endpoints["results"], "path"),
        AFFECTED,
        "{endpoints}"
    );
}
