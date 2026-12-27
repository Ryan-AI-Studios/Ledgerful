//! 0798: what a file calls or names outside any function is a use by the file.

use std::fs;
use std::path::{Path, PathBuf};

use camino::Utf8PathBuf;
use ledgerful::config::model::Config;
use ledgerful::index::incremental::IncrementalSyncEngine;
use ledgerful::index::orchestrator::ProjectIndexer;
use ledgerful::state::storage::StorageManager;
use ledgerful::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
use tempfile::tempdir;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const A_RS: &str = "pub fn sync_file() {}\npub fn compute() -> u8 { 1 }\npub fn stray() {}\n\
                    pub struct Row;\nimpl Row {\n    pub fn make() -> u8 { 2 }\n}\n";
/// `stray` is not imported: only its file has the name.
const TOP_RS: &str = "use crate::a::{Row, compute, sync_file};\n\
                      fn helper() -> u8 { 1 }\n\
                      pub struct Methods { pub x: Option<fn()> }\n\
                      pub static IO: Methods = Methods { x: Some(sync_file) };\n\
                      pub const SIZE: u8 = compute();\n\
                      pub const FIRST: fn() -> u8 = helper;\n\
                      pub const OWN: u8 = helper();\n\
                      pub const MAKE: fn() -> u8 = Row::make;\n\
                      pub const STRAY: fn() = stray;\n\
                      pub fn outer() { fn inner() {} }\n\
                      pub const INNER: fn() = inner;\n\
                      pub fn run() { sync_file(); }\n";
const LIB_TS: &str = "export function generate(n) { return n; }\nexport function envMap() {}\n\
                      export function limiter() {}\nexport function lonely() {}\n\
                      export function shared() {}\nexport function given() {}\n\
                      export function sealed(c) {}\n";
/// `lonely` is not imported. `inBlock` is defined inside a callback, and what
/// `module.exports` gives out is not used by that.
const MOCK_TS: &str = "import { generate, envMap, limiter, shared, given, sealed } from './lib';\n\
                       function local() {}\n\
                       export const MOCK = generate(90);\n\
                       Deno.test('x', () => { envMap(); local(); });\n\
                       app.use(limiter);\n\
                       lonely();\n\
                       const TABLE = [shared];\n\
                       describe('d', () => { function inBlock() {} it('y', () => inBlock()); });\n\
                       export const run = () => { limiter(); };\n\
                       @sealed\nclass Shop {}\n\
                       module.exports = { given };\n";
const ROWS_PY: &str = "def parse(row):\n    return row\n\n\ndef cached(f):\n    return f\n\n\ndef build():\n    return 1\n\n\n\
                       def unused():\n    pass\n";
/// `helper` of the loop is a value, `inner` is inside a function, `unused` is
/// not imported and `parse` in an annotation is no use.
const JOB_PY: &str = "from .rows import parse, build, cached\n\n\n\
                      @cached\ndef main():\n    pass\n\n\n\
                      TABLE = build()\n\
                      HOOKS = {\"parse\": parse}\n\
                      for helper in all():\n    helper()\n\n\n\
                      def helper():\n    pass\n\n\n\
                      def outer():\n    def inner():\n        pass\n\n\n\
                      inner()\n\
                      unused()\n\n\
                      if __name__ == \"__main__\":\n    main()\n";

const EXPECTED: [&str; 14] = [
    "pkg/job.py -> pkg/job.py:main calls",
    "pkg/job.py -> pkg/rows.py:build calls",
    "pkg/job.py -> pkg/rows.py:cached names",
    "pkg/job.py -> pkg/rows.py:parse names",
    "src/mock.ts -> src/lib.ts:envMap calls",
    "src/mock.ts -> src/lib.ts:generate calls",
    "src/mock.ts -> src/lib.ts:limiter names",
    "src/mock.ts -> src/lib.ts:sealed names",
    "src/mock.ts -> src/lib.ts:shared names",
    "src/mock.ts -> src/mock.ts:local calls",
    "src/top.rs -> src/a.rs:Row.make names",
    "src/top.rs -> src/a.rs:compute calls",
    "src/top.rs -> src/a.rs:sync_file names",
    "src/top.rs -> src/top.rs:helper calls",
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

fn database(root: &Path) -> PathBuf {
    root.join(".ledgerful").join("state").join("ledger.db")
}

fn repository(root: &Path, files: &[(&str, &str)]) {
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    for (path, content) in files {
        write(root, path, content);
    }
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);
}

fn strings(root: &Path, sql: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(database(root)).unwrap();
    let mut statement = conn.prepare(sql).unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// `file -> file:function calls|names` of every use outside a function.
fn uses(root: &Path) -> Vec<String> {
    strings(
        root,
        "SELECT uf.file_path || ' -> ' || cf.file_path || ':' || c.qualified_name \
                || CASE u.is_call WHEN 1 THEN ' calls' ELSE ' names' END \
         FROM file_uses u \
         JOIN project_files uf ON uf.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         JOIN project_files cf ON cf.id = c.file_id \
         ORDER BY 1",
    )
}

/// The uses with their line and evidence.
fn whole_uses(root: &Path) -> Vec<String> {
    strings(
        root,
        "SELECT uf.file_path || ':' || u.line || ' ' || c.qualified_name || ' ' \
                || u.is_call || ' ' || u.evidence \
         FROM file_uses u \
         JOIN project_files uf ON uf.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         ORDER BY 1",
    )
}

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", "pub mod a;\npub mod top;\n"),
        ("src/a.rs", A_RS),
        ("src/top.rs", TOP_RS),
        ("src/lib.ts", LIB_TS),
        ("src/mock.ts", MOCK_TS),
        ("pkg/__init__.py", ""),
        ("pkg/rows.py", ROWS_PY),
        ("pkg/job.py", JOB_PY),
    ]
}

#[test]
#[allow(non_snake_case)]
fn watch_and_a_build_give_the_same_uses_outside_functions__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(root, &files());
    assert_eq!(uses(root), EXPECTED);
    // The call wins over the name before it.
    assert!(
        whole_uses(root).contains(&"src/top.rs:7 helper 1 call_expr:helper()".to_string()),
        "{:?}",
        whole_uses(root)
    );
    // A function keeps its own row.
    let run = strings(
        root,
        "SELECT e.evidence FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = s.file_id \
         WHERE f.file_path = 'src/mock.ts' AND s.symbol_name = 'run'",
    );
    assert_eq!(run, ["call_expr:limiter()"]);

    // One target removed, one renamed, a whole file gone.
    let utf8 = Utf8PathBuf::from_path_buf(root.to_path_buf()).unwrap();
    let storage = StorageManager::init(&database(root)).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8);
    write(
        root,
        "src/a.rs",
        &A_RS.replace("pub fn sync_file() {}\n", ""),
    );
    write(
        root,
        "src/lib.ts",
        &LIB_TS.replace("function generate(", "function generateAll("),
    );
    fs::remove_file(root.join("pkg/rows.py")).unwrap();
    let event = |path: &str, kind| WatchEvent {
        path: Utf8PathBuf::from_path_buf(root.join(path)).unwrap(),
        kind,
    };
    engine
        .process_batch(&WatchBatch::new(vec![
            event("src/a.rs", WatchEventKind::Modify),
            event("src/lib.ts", WatchEventKind::Modify),
            event("pkg/rows.py", WatchEventKind::Delete),
        ]))
        .unwrap();
    drop(engine);
    let gone = ["src/lib.ts:generate ", "sync_file ", "pkg/rows.py:"];
    let kept: Vec<&str> = EXPECTED
        .into_iter()
        .filter(|row| !gone.iter().any(|name| row.contains(name)))
        .collect();
    assert_eq!(kept.len(), 9);
    assert_eq!(uses(root), kept);

    let watched = whole_uses(root);
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(uses(root), kept);
    assert_eq!(whole_uses(root), watched);

    // A file takes its uses with it.
    fs::remove_file(root.join("src/mock.ts")).unwrap();
    ledgerful(root, &["index", "--incremental"]);
    assert!(
        uses(root).iter().all(|row| !row.starts_with("src/mock.ts")),
        "{:?}",
        uses(root)
    );
}

fn unreachable_names(root: &Path) -> Vec<String> {
    let stdout = ledgerful(
        root,
        &["dead-code", "--json", "--threshold", "0", "--limit", "50"],
    );
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let mut names: Vec<String> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| {
            finding["factors"].as_array().is_some_and(|factors| {
                factors
                    .iter()
                    .any(|factor| factor == "unreachableFromEntrypoints")
            })
        })
        .filter_map(|finding| finding["symbolName"].as_str().map(str::to_string))
        .collect();
    names.sort();
    names
}

#[test]
#[allow(non_snake_case)]
fn a_function_used_by_a_constant_is_reachable__slow() {
    const MAIN: &str = "fn below() -> u8 { 1 }\nfn by_const() -> u8 { below() }\n\
                        fn unused() -> u8 { 2 }\nfn main() {}\n";
    let with_const = format!("{MAIN}const X: u8 = by_const();\n");
    for (main, expected) in [
        (MAIN, &["below", "by_const", "unused"][..]),
        (with_const.as_str(), &["unused"]),
    ] {
        let tmp = tempdir().unwrap();
        let root = nested_repo_root(tmp.path());
        let root = root.as_path();
        repository(root, &[("Cargo.toml", MANIFEST), ("src/main.rs", main)]);
        assert_eq!(unreachable_names(root), expected, "{main}");
    }
}

#[test]
#[allow(non_snake_case)]
fn an_edit_of_a_function_that_a_constant_uses_names_the_file__slow() {
    const A: &str = "pub fn compute() -> u8 { 1 }\n";
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(
        root,
        &[
            ("Cargo.toml", MANIFEST),
            ("src/lib.rs", "pub mod a;\npub mod top;\n"),
            ("src/a.rs", A),
            (
                "src/top.rs",
                "use crate::a::compute;\npub const SIZE: u8 = compute();\n",
            ),
        ],
    );
    write(root, "src/a.rs", "pub fn compute() -> u8 { 2 }\n");
    let stdout = ledgerful(root, &["change-context", "--json"]);
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert!(
        report["riskReasons"]
            .to_string()
            .contains("Structurally coupled: src/top.rs uses compute"),
        "{stdout}"
    );
    assert!(
        report["readSet"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "src/top.rs"),
        "{stdout}"
    );
}

#[test]
#[allow(non_snake_case)]
fn files_that_use_an_edited_function_are_capped_everywhere__slow() {
    const LIB: &str = "export function load() { return 1; }\nexport const FIRST = load();\n";
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    let users: Vec<String> = (0..60).map(|n| format!("src/u{n:02}.ts")).collect();
    let mut files = vec![("src/lib.ts", LIB)];
    files.extend(users.iter().map(|user| {
        (
            user.as_str(),
            "import { load } from './lib';\nexport const X = load();\n",
        )
    }));
    repository(root, &files);
    write(root, "src/lib.ts", &LIB.replace("return 1", "return 2"));
    let stdout = ledgerful(root, &["scan", "--impact", "--json"]);
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let couplings = report["structuralCouplings"].as_array().unwrap();
    assert_eq!(couplings.len(), 50, "{stdout}");
    let must_touch = report["blastRadius"]["mustTouchFiles"].as_array().unwrap();
    assert_eq!(must_touch.len(), 50, "{stdout}");
    assert!(
        couplings
            .iter()
            .all(|coupling| must_touch.contains(&coupling["callerFilePath"])),
        "{stdout}"
    );
    let notes = report["blastRadius"]["honestyNotes"].to_string();
    assert_eq!(notes.matches("capped at 50").count(), 1, "{notes}");
}
