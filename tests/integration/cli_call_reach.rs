//! 0762: no link to a Rust function that the call cannot reach, on a full and on
//! an incremental index and with `watch`.

use std::fs;
use std::path::Path;

use camino::Utf8PathBuf;
use ledgerful::config::model::Config;
use ledgerful::index::incremental::IncrementalSyncEngine;
use ledgerful::index::orchestrator::ProjectIndexer;
use ledgerful::state::storage::StorageManager;
use ledgerful::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
use tempfile::tempdir;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
}

fn database(root: &Path) -> std::path::PathBuf {
    root.join(".ledgerful").join("state").join("ledger.db")
}

/// `caller -> callee`, or the status of an unlinked call, of the method calls.
fn calls(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(database(root)).unwrap();
    let mut statement = conn
        .prepare(
            "SELECT s.symbol_name || ':' || COALESCE(c.qualified_name, e.unresolved_callee) \
                    || ' -> ' || e.resolution_status \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
             WHERE e.call_kind = 'METHOD_CALL' ORDER BY 1",
        )
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// `resolve` is private with two parameters and `abort` is `pub(super)`; the
/// calls in `run` are of other types.
const RUN: &str = "pub fn run(how: How, handle: Handle) {\n    \
                   how.resolve(1);\n    \
                   handle.abort();\n}\n";

const EXPECTED: [&str; 4] = [
    "own:ResolverPool.resolve -> RESOLVED",
    "run:abort -> UNRESOLVED",
    "run:resolve -> UNRESOLVED",
    "stop:MigrationTx.abort -> RESOLVED",
];

#[test]
#[allow(non_snake_case)]
fn a_call_is_not_linked_to_what_it_cannot_reach__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(
        root,
        "src/lib.rs",
        "pub mod egress;\npub mod ledger;\npub mod run;\n",
    );
    write(
        root,
        "src/egress.rs",
        "pub struct ResolverPool;\n\
         impl ResolverPool {\n    \
         fn resolve(&self, host: u8, port: u8, timeout: u8) {}\n}\n\
         pub fn own(pool: ResolverPool) {\n    pool.resolve(1, 2, 3);\n}\n",
    );
    write(root, "src/ledger/mod.rs", "mod tx;\nmod commit;\n");
    write(
        root,
        "src/ledger/tx.rs",
        "pub struct MigrationTx;\n\
         impl MigrationTx {\n    pub(super) fn abort(self) {}\n}\n",
    );
    write(
        root,
        "src/ledger/commit.rs",
        "pub fn stop(tx: Tx) {\n    tx.abort();\n}\n",
    );
    write(root, "src/run.rs", RUN);
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    assert_eq!(calls(root), EXPECTED);

    write(root, "src/run.rs", &format!("// changed\n{RUN}"));
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(calls(root), EXPECTED);

    // An index of an older release: no facts, and the Rust files unchanged.
    let conn = rusqlite::Connection::open(database(root)).unwrap();
    conn.execute_batch(
        "UPDATE project_symbols SET metadata = NULL; \
         DELETE FROM index_metadata WHERE key = 'rust_call_facts'; \
         UPDATE index_metadata SET value = '6' WHERE key = 'call_graph_built';",
    )
    .unwrap();
    drop(conn);
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(calls(root), EXPECTED);

    // `watch` reads the changed file and resolves against the stored facts.
    let utf8 = Utf8PathBuf::from_path_buf(root.to_path_buf()).unwrap();
    let storage = StorageManager::init(&database(root)).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8.clone());
    write(root, "src/run.rs", &format!("// watched\n{RUN}"));
    engine
        .process_batch(&WatchBatch::new(vec![WatchEvent {
            path: utf8.join("src/run.rs"),
            kind: WatchEventKind::Modify,
        }]))
        .unwrap();
    drop(engine);
    assert_eq!(calls(root), EXPECTED);
}

/// 0783: a test with the name of the function it tests has a row of its own, and
/// each call goes to the one of its module.
#[test]
fn a_function_and_its_test_with_one_name_are_two() {
    let tmp = tempdir().unwrap();
    let root = &nested_repo_root(tmp.path());
    setup_git_repo(root);
    let user = "pub fn render() -> u8 { price() }\n\
                fn price() -> u8 { 1 }\n\
                pub fn page() -> u8 { render() }\n\
                #[cfg(test)]\nmod tests {\n    use super::*;\n    \
                fn price() -> u8 { 2 }\n    \
                fn own() -> u8 { self::price() }\n    \
                #[test]\n    fn render() { let one = crate::user::render(); price(); }\n}\n";
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod user;\npub mod other;\n");
    write(root, "src/user.rs", user);
    write(
        root,
        "src/other.rs",
        "use crate::user::render;\npub fn show() -> u8 { render() }\n\
         mod a {\n#[cfg(test)]\nmod tests {\nfn load() {}\nfn in_a() { load() }\n}\n}\n\
         mod b {\n#[cfg(test)]\nmod tests {\nfn load() {}\nfn in_b() { load() }\n}\n}\n\
         pub fn load() {}\n\
         pub struct A;\nimpl A { pub fn label() {} }\n\
         pub struct B;\nimpl B { pub fn label() {} }\n",
    );
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);
    let read = |sql: &str| -> Vec<String> {
        rusqlite::Connection::open(database(root))
            .unwrap()
            .prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let linked = || {
        read(
            "SELECT s.qualified_name || ' -> ' || COALESCE(c.qualified_name, '?') \
             FROM structural_edges e JOIN project_symbols s ON s.id = e.caller_symbol_id \
             LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
             WHERE e.unresolved_callee IS NULL ORDER BY 1",
        )
    };
    // Each of several namesakes has its own kind.
    assert_eq!(
        read(
            "SELECT qualified_name || ' ' || entrypoint_kind FROM project_symbols \
             WHERE symbol_name IN ('load', 'label') ORDER BY 1"
        ),
        [
            "A.label PUBLIC_API",
            "B.label PUBLIC_API",
            "a::tests::load INTERNAL",
            "b::tests::load INTERNAL",
            "load PUBLIC_API",
        ]
    );
    let expected = [
        "in_a -> a::tests::load",
        "in_b -> b::tests::load",
        "own -> tests::price",
        "page -> render",
        "render -> price",
        "show -> render",
        "tests::render -> render",
        "tests::render -> tests::price",
    ];
    assert_eq!(linked(), expected);
    let tests = "SELECT qualified_name FROM project_symbols WHERE entrypoint_kind = 'TEST'";
    assert_eq!(read(tests), ["tests::render"]);

    // The same after a run that reads only the changed file.
    write(root, "src/user.rs", &format!("{user}// a remark\n"));
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(linked(), expected);
}

/// 0787: the row of a deleted file stays, but an import means the file that took
/// its place.
#[test]
fn a_renamed_script_keeps_its_callers() {
    let tmp = tempdir().unwrap();
    let root = &nested_repo_root(tmp.path());
    setup_git_repo(root);
    write(
        root,
        "src/Row.ts",
        "export function Row() { return null; }\n",
    );
    // A second function of the name: the import has to decide.
    write(
        root,
        "src/other.ts",
        "export function Row() { return 1; }\n",
    );
    write(
        root,
        "src/App.tsx",
        "import { Row } from './Row';\n\
         export function App() { return <Row />; }\nexport function call() { return Row(); }\n",
    );
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    let callees = || -> Vec<String> {
        rusqlite::Connection::open(database(root))
            .unwrap()
            .prepare(
                "SELECT s.symbol_name || ' ' || COALESCE(f.file_path, '-') \
                 FROM structural_edges e \
                 JOIN project_symbols s ON s.id = e.caller_symbol_id \
                 LEFT JOIN project_files f ON f.id = e.callee_file_id ORDER BY 1",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(callees(), ["App src/Row.ts", "call src/Row.ts"]);

    std::fs::rename(root.join("src/Row.ts"), root.join("src/Row.tsx")).unwrap();
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(callees(), ["App src/Row.tsx", "call src/Row.tsx"]);
}

/// 0785: an older release read `.js` files without JSX, so a function around a
/// tag could have no row. Such an index reads them once more.
#[test]
fn an_older_index_reads_scripts_with_jsx_again() {
    let tmp = tempdir().unwrap();
    let root = &nested_repo_root(tmp.path());
    setup_git_repo(root);
    let page = "export function Row() { return null; }\n\
                export function Page() {\n  return <div>it's <Row /><Ui.Box /><Link /></div>;\n}\n";
    write(root, "src/page.js", page);
    // No file says that these are the `Ui.Box` and `Link` of the page.
    let other = "export class Ui { Box() {} }\nexport function Link() {}\n";
    write(root, "src/other.js", other);
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    let callers = || -> Vec<String> {
        rusqlite::Connection::open(database(root))
            .unwrap()
            .prepare(
                "SELECT s.symbol_name FROM structural_edges e \
                 JOIN project_symbols s ON s.id = e.caller_symbol_id \
                 JOIN project_symbols t ON t.id = e.callee_symbol_id \
                 WHERE t.symbol_name IN ('Row', 'Box', 'Link')",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(callers(), ["Page"]);

    rusqlite::Connection::open(database(root))
        .unwrap()
        .execute_batch(
            "DELETE FROM structural_edges; \
             UPDATE project_symbols SET symbol_name = 'gone', qualified_name = 'gone' \
             WHERE symbol_name = 'Page'; \
             DELETE FROM index_metadata WHERE key = 'script_facts'; \
             UPDATE index_metadata SET value = '8' WHERE key = 'call_graph_built';",
        )
        .unwrap();
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(callers(), ["Page"]);
}

/// 0882: an older release searched the text of a decorator. Its index reads the
/// Python files again, so the rows come without an edit of a file.
#[test]
#[allow(non_snake_case)]
fn an_older_index_reads_python_routes_again__slow() {
    let tmp = tempdir().unwrap();
    let root = &nested_repo_root(tmp.path());
    setup_git_repo(root);
    let app = "from flask import Blueprint, Flask\n\n\
               app = Flask(__name__)\n\
               pay = Blueprint('pay', __name__, url_prefix='/v1')\n\n\
               @pay.post('/pay')\ndef take():\n    return 1\n\n\
               app.register_blueprint(pay)\n";
    write(root, "app.py", app);
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    let routes = || -> Vec<String> {
        rusqlite::Connection::open(database(root))
            .unwrap()
            .prepare(
                "SELECT method || ' ' || coalesce(mount_prefix, '') || path_pattern \
                 || ' ' || framework FROM api_routes",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(routes(), ["POST /v1/pay flask"]);

    rusqlite::Connection::open(database(root))
        .unwrap()
        .execute_batch(
            "DELETE FROM api_routes; \
             UPDATE index_metadata SET value = '15' WHERE key = 'script_facts';",
        )
        .unwrap();
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(routes(), ["POST /v1/pay flask"]);
}

/// 0783: a report tells the test and the function of one name apart.
#[test]
#[allow(non_snake_case)]
fn a_report_names_the_test_beside_the_function_of_its_name__slow() {
    let tmp = tempdir().unwrap();
    let root = &nested_repo_root(tmp.path());
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n.ledgerful/\n");
    let user = |price: u8| {
        format!(
            "pub fn render() -> u8 {{ {price} }}\n\
             #[cfg(test)]\nmod tests {{\n    \
             #[test]\n    fn render() {{ let one = crate::user::render(); assert_eq!(one, 1); }}\n}}\n"
        )
    };
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod user;\npub mod page;\n");
    write(
        root,
        "src/page.rs",
        "use crate::user::render;\npub fn show() -> u8 { render() }\n",
    );
    write(root, "src/user.rs", &user(1));
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);
    write(root, "src/user.rs", &user(2));
    let (stdout, stderr, code) = run_cli_isolated(root, &["scan", "--impact", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let coupled: Vec<&str> = report["riskReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason.as_str()?.strip_prefix("Structurally coupled: "))
        .collect();
    assert_eq!(
        coupled,
        ["show calls render", "tests::render calls render"],
        "{stdout}"
    );

    // Without the function: its test has the bare name in the new text, and after
    // that in the index too, but the function is gone all the same.
    let without = user(1).split_once('\n').unwrap().1.to_string();
    write(root, "src/user.rs", &without);
    for index in ["older", "newer"] {
        let (stdout, stderr, code) = run_cli_isolated(root, &["scan", "--impact", "--json"]);
        assert_eq!(code, 0, "{stderr}");
        let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
        let reasons = report["riskReasons"].to_string();
        assert!(
            reasons.contains("Public symbol removed: render"),
            "{stdout}"
        );
        assert!(!reasons.contains("Public symbol modified"), "{stdout}");
        let mut callers: Vec<(&str, bool)> = report["blastRadius"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|edge| {
                let gone = edge["evidence"].as_str()?.starts_with("target_removed:");
                Some((edge["fromSymbol"].as_str()?, gone))
            })
            .filter(|(from, _)| *from == "show")
            .collect();
        callers.dedup();
        assert_eq!(callers, [("show", true)], "{index} index: {stdout}");
        ledgerful(root, &["index", "--incremental"]);
    }
}
