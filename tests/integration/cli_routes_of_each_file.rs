//! 0858: a route is identified by its registration file too, so services with
//! the same route each keep theirs.

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::tempdir;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

const COMMON: &str = "export function common() {\n  return 1;\n}\n";
const FOR_API: &str = "export function forApi() {\n  return 2;\n}\n";
const FOR_WORKER: &str = "export function forWorker() {\n  return 3;\n}\n";

fn service(name: &str, own: &str) -> String {
    format!(
        "import {{ common }} from \"../../shared/common\";\n\
         import {{ {own} }} from \"../../shared/{name}\";\n\
         function {name}Health(req, res) {{\n  res.send(common());\n}}\n\
         function {name}Metrics(req, res) {{\n  res.send({own}());\n}}\n\
         app.get(\"/health\", {name}Health);\n\
         app.get(\"/metrics\", {name}Metrics);\n"
    )
}

/// What a build makes of the `api` service.
const API_SCRIPT: &str = "const { common } = require(\"../../shared/common\");\n\
     const { forApi } = require(\"../../shared/api\");\n\
     function apiHealth(req, res) {\n  res.send(common());\n}\n\
     function apiMetrics(req, res) {\n  res.send(forApi());\n}\n\
     app.get(\"/health\", apiHealth);\n\
     app.get(\"/metrics\", apiMetrics);\n";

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

fn sorted(rows: &Value, key: &str) -> Vec<String> {
    let mut found: Vec<String> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[key].as_str().unwrap().to_string())
        .collect();
    found.sort_unstable();
    found
}

/// The handlers that both surfaces name as affected.
fn assert_affected(root: &Path, handlers: &[&str]) {
    let context = json(root, &["change-context", "--json", "--detail", "standard"]);
    let report = &context["affectedFlows"];
    assert_eq!(report["flowTotal"], handlers.len(), "{report}");
    assert_eq!(
        sorted(&report["flows"], "handlerSymbolName"),
        handlers,
        "{report}"
    );
    let changed = json(root, &["endpoints", "--changed", "--json"]);
    assert_eq!(
        sorted(&changed["results"], "handler"),
        handlers,
        "{changed}"
    );
}

#[test]
#[allow(non_snake_case)]
fn services_with_the_same_route_each_keep_theirs__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    write(root, "shared/common.ts", COMMON);
    write(root, "shared/api.ts", FOR_API);
    write(root, "shared/worker.ts", FOR_WORKER);
    write(root, "api/src/index.ts", &service("api", "forApi"));
    write(root, "worker/src/index.ts", &service("worker", "forWorker"));
    write(root, "api/dist/index.js", API_SCRIPT);
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);

    let all = json(root, &["endpoints", "--json"]);
    assert_eq!(
        sorted(&all["results"], "handler"),
        ["apiHealth", "apiMetrics", "workerHealth", "workerMetrics"],
        "{all}"
    );
    assert_eq!(
        sorted(&all["results"], "registrationFile"),
        [
            "api/src/index.ts",
            "api/src/index.ts",
            "worker/src/index.ts",
            "worker/src/index.ts"
        ],
        "{all}"
    );

    write(root, "shared/api.ts", &FOR_API.replace('2', "20"));
    assert_affected(root, &["apiMetrics"]);

    write(root, "shared/api.ts", FOR_API);
    write(root, "shared/common.ts", &COMMON.replace('1', "10"));
    assert_affected(root, &["apiHealth", "workerHealth"]);
}
