//! 0763: `watch` keeps the callers of a file that it reads again.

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
const UTIL: &str = "pub fn load() {}\npub fn save(a: u8) {}\n";
const RUN: &str = "use crate::util::{load, save};\n\
                   pub fn run() {\n    load();\n    save(1);\n}\n";

const BOTH: [&str; 2] = [
    "run -> src/util.rs:load RESOLVED",
    "run -> src/util.rs:save RESOLVED",
];
const NEITHER: [&str; 2] = ["run -> load UNRESOLVED", "run -> save UNRESOLVED"];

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

fn repository(root: &Path) {
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", "pub mod run;\npub mod util;\n");
    write(root, "src/util.rs", UTIL);
    write(root, "src/run.rs", RUN);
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

/// `caller -> callee STATUS` of every call.
fn calls(root: &Path) -> Vec<String> {
    strings(
        root,
        "SELECT s.symbol_name || ' -> ' \
                || COALESCE(f.file_path || ':' || c.qualified_name, e.unresolved_callee) \
                || ' ' || e.resolution_status \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
         LEFT JOIN project_files f ON f.id = e.callee_file_id \
         ORDER BY 1",
    )
}

/// Every column of every call, with names in place of ids.
fn rows(root: &Path) -> Vec<String> {
    strings(
        root,
        "SELECT sf.file_path || ':' || s.qualified_name || ' ' || e.caller_file_id || ' -> ' \
                || COALESCE(f.file_path || ':' || c.qualified_name, '') || ' ' \
                || COALESCE(e.unresolved_callee, '') || ' ' || e.call_kind || ' ' \
                || e.resolution_status || ' ' || e.confidence || ' ' || COALESCE(e.evidence, '') \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files sf ON sf.id = s.file_id \
         LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
         LEFT JOIN project_files f ON f.id = e.callee_file_id \
         ORDER BY 1",
    )
}

fn engine(root: &Path) -> IncrementalSyncEngine {
    let utf8 = Utf8PathBuf::from_path_buf(root.to_path_buf()).unwrap();
    let storage = StorageManager::init(&database(root)).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    IncrementalSyncEngine::new(indexer, utf8)
}

fn batch(engine: &mut IncrementalSyncEngine, root: &Path, kind: WatchEventKind, paths: &[&str]) {
    let events = paths
        .iter()
        .map(|path| WatchEvent {
            path: Utf8PathBuf::from_path_buf(root.join(path)).unwrap(),
            kind: kind.clone(),
        })
        .collect();
    engine.process_batch(&WatchBatch::new(events)).unwrap();
}

/// The calls from `run` to `util.rs` that the graph store has.
fn graph_calls(engine: &IncrementalSyncEngine) -> usize {
    engine
        .indexer
        .cozo()
        .unwrap()
        .run_script("?[source, target, relation] := *edge{source, target, relation}")
        .unwrap()
        .rows
        .iter()
        .filter(|row| {
            let row = format!("{row:?}");
            row.contains("src/run.rs::run") && row.contains("src/util.rs::")
        })
        .count()
}

#[test]
#[allow(non_snake_case)]
fn watch_keeps_the_callers_of_a_changed_file__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(root);
    assert_eq!(calls(root), BOTH);
    let mut engine = engine(root);
    assert_eq!(graph_calls(&engine), 2);

    // Caller and callee in one batch: no call twice.
    write(root, "src/util.rs", &format!("// three\n{UTIL}"));
    write(root, "src/run.rs", &format!("// three\n{RUN}"));
    batch(
        &mut engine,
        root,
        WatchEventKind::Modify,
        &["src/util.rs", "src/run.rs"],
    );
    assert_eq!(calls(root), BOTH);
    assert_eq!(graph_calls(&engine), 2);

    // Two batches in a row that change bodies only.
    for body in ["// one\n", "// two\n"] {
        write(root, "src/util.rs", &format!("{body}{UTIL}"));
        batch(&mut engine, root, WatchEventKind::Modify, &["src/util.rs"]);
        assert_eq!(calls(root), BOTH);
        assert_eq!(graph_calls(&engine), 2);
    }
    drop(engine);

    let watched = rows(root);
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(rows(root), watched);
}

#[test]
#[allow(non_snake_case)]
fn watch_leaves_a_call_unresolved_when_its_target_changed__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(root);

    // Another number of parameters for one, the other as it was.
    let mut watching = engine(root);
    write(
        root,
        "src/util.rs",
        "pub fn load() {}\npub fn save(a: u8, b: u8) {}\n",
    );
    batch(
        &mut watching,
        root,
        WatchEventKind::Modify,
        &["src/util.rs"],
    );
    assert_eq!(
        calls(root),
        ["run -> save UNRESOLVED", "run -> src/util.rs:load RESOLVED"]
    );
    assert_eq!(graph_calls(&watching), 1);

    // Renamed, and then back: only the next index links it again.
    write(root, "src/util.rs", "pub fn read() {}\n");
    batch(
        &mut watching,
        root,
        WatchEventKind::Modify,
        &["src/util.rs"],
    );
    assert_eq!(calls(root), NEITHER);
    assert_eq!(graph_calls(&watching), 0);
    write(root, "src/util.rs", UTIL);
    batch(
        &mut watching,
        root,
        WatchEventKind::Modify,
        &["src/util.rs"],
    );
    assert_eq!(calls(root), NEITHER);
    drop(watching);

    ledgerful(root, &["index", "--incremental", "--analyze-graph"]);
    assert_eq!(calls(root), BOTH);
    let mut watching = engine(root);
    fs::write(root.join("src/util.rs"), [0x80, 0x81, 0x82]).unwrap();
    batch(
        &mut watching,
        root,
        WatchEventKind::Modify,
        &["src/util.rs"],
    );
    assert_eq!(calls(root), NEITHER);
    assert_eq!(graph_calls(&watching), 0);
    drop(watching);

    // Not the old text: the record of the file keeps its hash.
    write(root, "src/util.rs", &format!("// back\n{UTIL}"));
    ledgerful(root, &["index", "--incremental", "--analyze-graph"]);
    assert_eq!(calls(root), BOTH);
    let mut watching = engine(root);
    fs::remove_file(root.join("src/util.rs")).unwrap();
    batch(
        &mut watching,
        root,
        WatchEventKind::Delete,
        &["src/util.rs"],
    );
    assert_eq!(calls(root), NEITHER);
    assert_eq!(graph_calls(&watching), 0);
}

/// 0801: a function that gets more visible is still what a call and a use mean.
#[test]
#[allow(non_snake_case)]
fn watch_keeps_calls_and_uses_of_a_function_that_is_now_public__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(root);
    let shared = "pub(crate) fn load() {}\npub(crate) fn save(a: u8) {}\n";
    write(root, "src/util.rs", shared);
    write(
        root,
        "src/run.rs",
        &format!("{RUN}pub const F: fn() = load;\npub const N: () = save(1);\n"),
    );
    ledgerful(root, &["index", "--incremental", "--analyze-graph"]);
    let uses = |root: &Path| {
        strings(
            root,
            "SELECT s.symbol_name || ' ' || u.is_call FROM file_uses u \
             JOIN project_symbols s ON s.id = u.callee_symbol_id ORDER BY 1",
        )
    };
    assert_eq!(calls(root), BOTH);
    assert_eq!(uses(root), ["load 0", "save 1"]);

    let mut watching = engine(root);
    write(root, "src/util.rs", UTIL);
    batch(
        &mut watching,
        root,
        WatchEventKind::Modify,
        &["src/util.rs"],
    );
    assert_eq!(calls(root), BOTH);
    assert_eq!(uses(root), ["load 0", "save 1"]);
    assert_eq!(graph_calls(&watching), 2);
}

/// 0806: with one more function of the name in the file, a call of the one in an
/// inline module is never given to the new one.
#[test]
#[allow(non_snake_case)]
fn watch_gives_no_call_to_a_new_namesake_in_another_module__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    repository(root);
    let inner = "pub mod inner {\n    pub fn load() {}\n}\npub fn save(a: u8) {}\n";
    write(root, "src/util.rs", inner);
    write(
        root,
        "src/run.rs",
        "pub fn run() {\n    crate::util::inner::load();\n    crate::util::save(1);\n}\n",
    );
    ledgerful(root, &["index", "--incremental", "--analyze-graph"]);
    assert_eq!(calls(root), BOTH);

    let mut watching = engine(root);
    // The new one, outside any module, has the bare name from now on.
    write(root, "src/util.rs", &format!("pub fn load() {{}}\n{inner}"));
    batch(
        &mut watching,
        root,
        WatchEventKind::Modify,
        &["src/util.rs"],
    );
    assert_eq!(calls(root), ["run -> load UNRESOLVED", BOTH[1]]);
    assert_eq!(graph_calls(&watching), 1);
    drop(watching);

    ledgerful(root, &["index", "--incremental", "--analyze-graph"]);
    assert_eq!(
        calls(root),
        ["run -> src/util.rs:inner::load RESOLVED", BOTH[1]]
    );
}
