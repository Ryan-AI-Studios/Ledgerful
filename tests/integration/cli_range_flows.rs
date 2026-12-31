//! 0888: `scan --pr` and `review` name the routes that call what a range
//! changed, as `change-context --base-ref` does.

use std::fs;
use std::path::Path;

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
