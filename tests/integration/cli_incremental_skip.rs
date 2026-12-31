//! 0733: `index --incremental` skips the call graph, routes, data models and
//! observability when nothing they read changed, and nothing else.

use crate::common::{git_add_and_commit, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const TABLES: [&str; 4] = [
    "structural_edges",
    "api_routes",
    "data_models",
    "observability_patterns",
];
const STEPS: [&str; 4] = ["call_graph", "routes", "data_models", "observability"];
/// Numbers that the skipped steps report.
const NUMBERS: [&str; 6] = [
    "ep_public_apis",
    "cg_total_edges",
    "cg_files_processed",
    "route_total_routes",
    "dm_total_models",
    "obs_total_patterns",
];

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const APP: &str = "pub fn run() {\n    helper();\n}\n\nfn helper() {}\n";
const ROUTES: &str = "use axum::Router;\nuse axum::routing::get;\n\n\
                      pub fn app() -> Router {\n    Router::new().route(\"/users\", get(get_users))\n}\n\n\
                      pub async fn get_users() {}\n";
const WORKFLOW: &str = "name: ci\non: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n";
const LINT_JOB: &str =
    "  lint:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo clippy\n";

fn model(name: &str) -> String {
    format!(
        "#[derive(sqlx::FromRow)]\npub struct {name} {{\n    pub id: i64,\n}}\n\n\
         pub fn load() {{\n    tracing::error!(\"loaded {name}\");\n}}\n"
    )
}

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
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {stdout}"))
}

fn incremental(root: &Path) -> Value {
    json(root, &["index", "--incremental", "--json"])
}

fn assert_skipped(out: &Value) {
    assert_eq!(out["up_to_date_steps"], serde_json::json!(STEPS), "{out}");
}

fn assert_ran(out: &Value) {
    assert_eq!(out["up_to_date_steps"], serde_json::json!([]), "{out}");
}

fn query(root: &Path, sql: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn.prepare(sql).unwrap();
    let width = statement.column_count();
    statement
        .query_map([], |row| {
            (0..width)
                .map(|i| row.get::<_, rusqlite::types::Value>(i))
                .collect::<Result<Vec<_>, _>>()
                .map(|values| format!("{values:?}"))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn ids(root: &Path) -> Vec<Vec<String>> {
    TABLES
        .iter()
        .map(|table| {
            let found = query(root, &format!("SELECT id FROM {table} ORDER BY id"));
            assert!(!found.is_empty(), "{table} is empty");
            found
        })
        .collect()
}

/// The four tables without ids and times.
fn contents(root: &Path) -> Vec<Vec<String>> {
    [
        "SELECT f.file_path, s.qualified_name, c.qualified_name, e.unresolved_callee, \
         e.resolution_status FROM structural_edges e \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id ORDER BY 1, 2, 3, 4, 5",
        "SELECT f.file_path, r.method, r.path_pattern, r.handler_symbol_name FROM api_routes r \
         JOIN project_files f ON f.id = r.handler_file_id ORDER BY 1, 2, 3, 4",
        "SELECT f.file_path, m.model_name, m.model_kind FROM data_models m \
         JOIN project_files f ON f.id = m.model_file_id ORDER BY 1, 2, 3",
        "SELECT f.file_path, o.line_start, o.pattern_kind, o.evidence FROM observability_patterns o \
         JOIN project_files f ON f.id = o.file_id ORDER BY 1, 2, 3, 4",
    ]
    .iter()
    .map(|sql| query(root, sql))
    .collect()
}

/// A project with rows in all four tables, indexed once. Returns that run.
fn indexed_project() -> (tempfile::TempDir, Value) {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", "mod app;\nmod routes;\nmod account;\n");
    write(root, "src/app.rs", APP);
    write(root, "src/routes.rs", ROUTES);
    write(root, "src/account.rs", &model("Account"));
    write(root, "src/gone.rs", &model("Gone"));
    write(root, ".github/workflows/ci.yml", WORKFLOW);
    write(root, ".env.example", "APP_TOKEN=\n");
    write(root, "README.md", "# Demo\n\nText.\n");
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    let first = json(root, &["index", "--json"]);
    assert_ran(&first);
    (tmp, first)
}

#[test]
#[allow(non_snake_case)]
fn a_second_run_skips_the_steps_and_leaves_their_tables__slow() {
    let (tmp, first) = indexed_project();
    let root = tmp.path();
    let before = ids(root);
    let second = incremental(root);
    assert_skipped(&second);
    for number in NUMBERS {
        assert_eq!(second[number], first[number], "{number}");
    }
    assert_eq!(before, ids(root));
    let human = ledgerful(root, &["index", "--incremental"]);
    assert!(human.contains("Up to date, not built again"), "{human}");
    assert_eq!(before, ids(root));
}

#[test]
#[allow(non_snake_case)]
fn after_a_change_the_steps_run_and_the_tables_equal_a_full_index__slow() {
    let (tmp, _) = indexed_project();
    let root = tmp.path();
    let check = |case: &str| {
        assert_ran(&incremental(root));
        let found = contents(root);
        assert_skipped(&incremental(root));
        assert_ran(&json(root, &["index", "--json"]));
        assert_eq!(found, contents(root), "{case}");
    };
    write(root, "src/account.rs", &model("Changed"));
    check("changed file");
    write(root, "src/new.rs", &model("Added"));
    check("new file");
    fs::remove_file(root.join("src/gone.rs")).unwrap();
    check("deleted file");
}

#[test]
#[allow(non_snake_case)]
fn other_files_are_taken_in_while_the_steps_are_skipped__slow() {
    let (tmp, _) = indexed_project();
    let root = tmp.path();
    write(
        root,
        ".github/workflows/ci.yml",
        &format!("{WORKFLOW}{LINT_JOB}"),
    );
    write(root, ".env.example", "APP_TOKEN=\nAPP_REGION=\n");
    write(root, "README.md", "# Renamed\n\nText.\n");
    assert_skipped(&incremental(root));
    for (sql, expected) in [
        ("SELECT job_name FROM ci_gates", "lint"),
        ("SELECT var_name FROM env_declarations", "APP_REGION"),
        ("SELECT title FROM project_docs", "Renamed"),
    ] {
        let found = query(root, sql);
        assert!(
            found.iter().any(|row| row.contains(expected)),
            "{sql}: {found:?}"
        );
    }
}

/// Where the calls of `run` go.
fn run_calls(root: &Path) -> Vec<String> {
    query(
        root,
        "SELECT COALESCE(g.file_path, e.resolution_status) FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         LEFT JOIN project_files g ON g.id = e.callee_file_id \
         WHERE s.symbol_name = 'run' ORDER BY 1",
    )
}

fn assert_calls(root: &Path, expected: &str) {
    let found = run_calls(root);
    assert_eq!(found, [format!("[Text({expected:?})]")]);
}

fn project_of(files: &[(&str, &str)]) -> tempfile::TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    for (path, content) in files {
        write(root, path, content);
    }
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);
    tmp
}

/// 0872: a change of only a `Cargo.toml` reaches the call graph.
#[test]
#[allow(non_snake_case)]
fn a_changed_cargo_toml_builds_the_call_graph_again__slow() {
    const KIT: &str = "[package]\nname = \"shared\"\nversion = \"0.1.0\"\n[lib]\nname = \"kit\"\n";
    let tmp = project_of(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        (
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\
             [dependencies]\nshared = { path = \"../shared\" }\n",
        ),
        (
            "crates/app/src/lib.rs",
            "use kit::load;\n\npub fn run() {\n    load();\n}\n",
        ),
        ("crates/shared/Cargo.toml", KIT),
        ("crates/shared/src/lib.rs", "pub fn load() {}\n"),
        (
            "crates/other/Cargo.toml",
            "[package]\nname = \"other\"\nversion = \"0.1.0\"\n",
        ),
        ("crates/other/src/lib.rs", "pub fn load() {}\n"),
    ]);
    let root = tmp.path();
    assert_calls(root, "crates/shared/src/lib.rs");
    assert_skipped(&incremental(root));

    write(
        root,
        "crates/shared/Cargo.toml",
        &KIT.replace("0.1.0", "0.2.0"),
    );
    assert_skipped(&incremental(root));

    write(
        root,
        "crates/shared/Cargo.toml",
        &KIT.replace("\"kit\"", "\"renamed\""),
    );
    assert_ran(&incremental(root));
    assert_calls(root, "AMBIGUOUS");
    assert_skipped(&incremental(root));

    write(root, "crates/shared/Cargo.toml", KIT);
    assert_ran(&incremental(root));
    assert_calls(root, "crates/shared/src/lib.rs");

    fs::remove_file(root.join("crates/shared/Cargo.toml")).unwrap();
    assert_ran(&incremental(root));
    assert_skipped(&incremental(root));
}

/// 0872: so does the name of a `package.json`, and a new `tsconfig.json`.
#[test]
#[allow(non_snake_case)]
fn a_changed_script_manifest_builds_the_call_graph_again__slow() {
    let tmp = project_of(&[
        (
            "app/main.ts",
            "import { load } from 'mylib';\n\nexport function run() {\n  load();\n}\n",
        ),
        ("lib/impl.ts", "export function load() {}\n"),
        ("lib/package.json", r#"{"name":"mylib"}"#),
    ]);
    let root = tmp.path();
    assert_calls(root, "lib/impl.ts");
    write(
        root,
        "lib/package.json",
        r#"{"name":"mylib","version":"2.0.0"}"#,
    );
    assert_skipped(&incremental(root));
    write(root, "lib/package.json", r#"{"name":"elsewhere"}"#);
    assert_ran(&incremental(root));
    assert_calls(root, "UNRESOLVED");
    assert_skipped(&incremental(root));

    let tmp = project_of(&[
        (
            "web/pages/main.ts",
            "import { load } from '@/ui/row';\n\nexport function run() {\n  load();\n}\n",
        ),
        ("web/src/ui/row.ts", "export function load() {}\n"),
        ("admin/src/ui/row.ts", "export function load() {}\n"),
    ]);
    let root = tmp.path();
    assert_calls(root, "AMBIGUOUS");
    write(root, "web/tsconfig.json", "{}\n");
    assert_ran(&incremental(root));
    assert_calls(root, "web/src/ui/row.ts");
    write(root, "web/tsconfig.json", "{ \"compilerOptions\": {} }\n");
    assert_skipped(&incremental(root));
}

/// 0881: an older version read the routes from the text.
#[test]
#[allow(non_snake_case)]
fn older_rust_facts_give_the_routes_again_without_a_change__slow() {
    let (tmp, _) = indexed_project();
    let root = tmp.path();
    let sql = "SELECT method, path_pattern, handler_symbol_name FROM api_routes ORDER BY 1, 2, 3";
    let expected = query(root, sql);
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    conn.execute_batch(
        "UPDATE api_routes SET method = 'DELETE', handler_symbol_name = 'wrong'; \
         UPDATE index_metadata SET value = '5' WHERE key = 'rust_call_facts';",
    )
    .unwrap();
    drop(conn);
    assert_ran(&incremental(root));
    assert_eq!(query(root, sql), expected);
}
