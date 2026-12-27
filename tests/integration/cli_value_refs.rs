//! 0797: a function that is handed over by name has a row from who hands it over.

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

const A_RS: &str = "pub fn load(x: u8) -> u8 { x }\npub fn other(x: u8) -> u8 { x }\n\
                    pub fn twice() {}\npub struct Row;\n\
                    impl Row {\n    pub fn from_line(x: u8) -> u8 { x }\n}\n";
/// `other` is not imported: only its file has the name.
const RUN_RS: &str = "use crate::a::{Row, load, twice};\n\
                      fn local(x: u8) -> u8 { x }\n\
                      fn keep<T>(_: T) {}\n\
                      pub fn run(v: Vec<u8>) {\n    \
                      v.iter().copied().map(local);\n    \
                      v.iter().copied().map(load);\n    \
                      v.iter().copied().map(Row::from_line);\n    \
                      twice();\n    keep(twice);\n    keep(other);\n}\n";
const ENTRY_TS: &str = "export function toEntry(x) { return x; }\n\
                        export function lonely() {}\n";
const PAGE_TSX: &str = "import { toEntry } from './entry';\n\
                        export function Page({ list, onDone }) {\n  \
                        const close = () => {};\n  \
                        list.map(toEntry);\n  \
                        return <Box onClose={close} onDone={onDone} other={lonely} />;\n}\n";
const ROWS_PY: &str = "def parse(row):\n    return row\n\n\ndef unused():\n    pass\n";
const JOB_PY: &str =
    "from .rows import parse\n\n\ndef work(rows):\n    return map(parse, rows), unused\n";

const EXPECTED: [&str; 5] = [
    "Page -> src/entry.ts:toEntry value:toEntry",
    "Page -> src/page.tsx:close value:close",
    "run -> src/a.rs:Row.from_line value:Row::from_line",
    "run -> src/a.rs:load value:load",
    "run -> src/run.rs:local value:local",
];
const PYTHON: &str = "work -> pkg/rows.py:parse value:parse";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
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

/// `caller -> callee evidence` of every row of a function handed over by name,
/// with the name in place of a missing callee.
fn values(root: &Path) -> Vec<String> {
    strings(
        root,
        "SELECT s.symbol_name || ' -> ' \
                || COALESCE(f.file_path || ':' || c.qualified_name, e.unresolved_callee) \
                || ' ' || e.evidence \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
         LEFT JOIN project_files f ON f.id = e.callee_file_id \
         WHERE e.evidence LIKE 'value:%' \
         ORDER BY 1",
    )
}

/// Every row, with names in place of ids.
fn rows(root: &Path) -> Vec<String> {
    strings(
        root,
        "SELECT sf.file_path || ':' || s.qualified_name || ' -> ' \
                || COALESCE(f.file_path || ':' || c.qualified_name, '') || ' ' \
                || COALESCE(e.unresolved_callee, '') || ' ' || e.call_kind || ' ' \
                || e.resolution_status || ' ' || COALESCE(e.evidence, '') \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files sf ON sf.id = s.file_id \
         LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
         LEFT JOIN project_files f ON f.id = e.callee_file_id \
         ORDER BY 1",
    )
}

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", "pub mod a;\npub mod run;\n"),
        ("src/a.rs", A_RS),
        ("src/run.rs", RUN_RS),
        ("src/entry.ts", ENTRY_TS),
        ("src/page.tsx", PAGE_TSX),
        ("pkg/__init__.py", ""),
        ("pkg/rows.py", ROWS_PY),
        ("pkg/job.py", JOB_PY),
    ]
}

#[test]
#[allow(non_snake_case)]
fn watch_and_a_build_give_the_same_rows_for_names__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(root, &files());
    let mut expected = vec![PYTHON];
    expected.extend(EXPECTED);
    expected.sort_unstable();
    let mut found = values(root);
    found.sort_unstable();
    assert_eq!(found, expected);
    // `twice` is called, so naming it adds nothing.
    let twice: Vec<String> = rows(root)
        .into_iter()
        .filter(|row| row.contains("src/a.rs:twice"))
        .collect();
    assert_eq!(twice.len(), 1, "{twice:?}");
    assert!(twice[0].contains("call_expr:twice()"), "{twice:?}");

    // One target renamed, one removed, a whole file gone.
    let utf8 = Utf8PathBuf::from_path_buf(root.to_path_buf()).unwrap();
    let storage = StorageManager::init(&database(root)).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8);
    write(
        root,
        "src/a.rs",
        "pub fn load_all(x: u8) -> u8 { x }\npub fn other(x: u8) -> u8 { x }\n\
         pub fn twice() {}\npub struct Row;\n",
    );
    write(root, "pkg/rows.py", "def parse_row(row):\n    return row\n");
    fs::remove_file(root.join("src/entry.ts")).unwrap();
    let event = |path: &str, kind| WatchEvent {
        path: Utf8PathBuf::from_path_buf(root.join(path)).unwrap(),
        kind,
    };
    engine
        .process_batch(&WatchBatch::new(vec![
            event("src/a.rs", WatchEventKind::Modify),
            event("pkg/rows.py", WatchEventKind::Modify),
            event("src/entry.ts", WatchEventKind::Delete),
        ]))
        .unwrap();
    drop(engine);
    let kept = [
        "Page -> src/page.tsx:close value:close",
        "run -> src/run.rs:local value:local",
    ];
    assert_eq!(values(root), kept);

    let watched = rows(root);
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(values(root), kept);
    assert_eq!(rows(root), watched);
}

#[test]
#[allow(non_snake_case)]
fn a_function_used_by_name_only_is_reachable__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(
        root,
        &[
            ("Cargo.toml", MANIFEST),
            (
                "src/main.rs",
                "fn handler(x: u8) -> u8 { x }\nfn unused(x: u8) -> u8 { x }\n\
                 fn main() {\n    let _ = Some(1).map(handler);\n}\n",
            ),
        ],
    );
    let (stdout, stderr, code) = run_cli_isolated(
        root,
        &["dead-code", "--json", "--threshold", "0", "--limit", "50"],
    );
    assert_eq!(code, 0, "{stderr}");
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let unreachable = |name: &str| {
        report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|finding| finding["symbolName"] == name)
            .any(|finding| {
                finding["factors"].as_array().is_some_and(|factors| {
                    factors
                        .iter()
                        .any(|factor| factor == "unreachableFromEntrypoints")
                })
            })
    };
    assert!(unreachable("unused"), "{stdout}");
    assert!(!unreachable("handler"), "{stdout}");
}
