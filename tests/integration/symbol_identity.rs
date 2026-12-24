//! 0759: functions with one name in different files are different graph nodes.

#![allow(non_snake_case)]

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

use camino::Utf8PathBuf;
use ledgerful::config::model::Config;
use ledgerful::index::graph_loader::build_native_graph;
use ledgerful::index::incremental::IncrementalSyncEngine;
use ledgerful::index::orchestrator::ProjectIndexer;
use ledgerful::state::storage::StorageManager;
use ledgerful::state::storage_cozo::{CozoStorage, GRAPH_REFRESH_COMMAND};
use ledgerful::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};

use crate::common::{nested_repo_root, setup_git_repo};

const CALLS: &str = "?[sf, sl, tf, tl] := *edge{source, target, relation: 'calls'}, \
     *node{id: source, label: sl, metadata: sm}, sf = maybe_get(sm, 'file_path'), \
     *node{id: target, label: tl, metadata: tm}, tf = maybe_get(tm, 'file_path')";

fn calls(cozo: &CozoStorage) -> BTreeSet<String> {
    let res = cozo.run_script(CALLS).expect("calls");
    res.rows
        .iter()
        .map(|row| {
            let text = |i: usize| match row.get(i) {
                Some(cozo::DataValue::Str(s)) => s.to_string(),
                other => panic!("not a string: {other:?}"),
            };
            format!("{}:{}>{}:{}", text(0), text(1), text(2), text(3))
        })
        .collect()
}

fn expected(calls: &[&str]) -> BTreeSet<String> {
    calls.iter().map(|call| call.to_string()).collect()
}

fn index_and_build(indexer: &mut ProjectIndexer) {
    indexer.full_index().expect("full index");
    indexer.build_call_graph().expect("call graph");
    let cozo = indexer.cozo().expect("cozo");
    build_native_graph(indexer.storage(), cozo, "full", &Config::default()).expect("graph");
}

fn run(root: &Utf8PathBuf, args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(args)
        .current_dir(root)
        .output()
        .expect("run ledgerful");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

#[test]
fn symbol_identity__one_name_in_two_files__stays_two_nodes__slow() {
    let tmp = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(nested_repo_root(tmp.path())).unwrap();
    setup_git_repo(root.as_std_path());
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    let files = [
        ("lib.rs", "pub mod a;\npub mod b;\npub mod c;\npub mod d;\n"),
        ("a.rs", "pub fn load() {}\npub fn run_a() { load(); }\n"),
        ("b.rs", "pub fn load() {}\npub fn run_b() { load(); }\n"),
        ("c.rs", "pub fn run_c() { crate::a::load(); }\n"),
        ("d.rs", "pub fn run_d(x: Unknown) { x.load(); }\n"),
    ];
    for (name, text) in files {
        fs::write(src.join(name), text).unwrap();
    }
    let state = root.join(".ledgerful").join("state");
    fs::create_dir_all(&state).unwrap();
    let storage = StorageManager::init(state.join("ledger.db").as_std_path()).unwrap();
    let mut indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
    index_and_build(&mut indexer);

    let all = expected(&[
        "src/a.rs:run_a>src/a.rs:load",
        "src/b.rs:run_b>src/b.rs:load",
        "src/c.rs:run_c>src/a.rs:load",
    ]);
    // `run_d` has an unresolved call: it adds nothing to either `load`.
    assert_eq!(calls(indexer.cozo().unwrap()), all);

    // A test can be linked to a file only (`a_tests.rs` to `a.rs`): no edge, no error.
    let linked = indexer
        .storage()
        .get_connection()
        .execute(
            "INSERT INTO test_mapping \
             (test_symbol_id, test_file_id, tested_file_id, mapping_kind, last_indexed_at) \
             SELECT id, file_id, file_id, 'MODULE', 'now' FROM project_symbols \
             WHERE symbol_name = 'run_a'",
            [],
        )
        .unwrap();
    assert_eq!(linked, 1);
    let cozo = indexer.cozo().unwrap();
    build_native_graph(indexer.storage(), cozo, "full", &Config::default()).expect("graph");
    assert_eq!(calls(cozo), all);
    let test_nodes = cozo
        .run_script("?[id] := *node{id, category: 'test'}")
        .unwrap();
    assert!(test_nodes.rows.is_empty(), "{:?}", test_nodes.rows);

    // `watch` on one file keeps the other file's edges and the callers of its own.
    let mut engine = IncrementalSyncEngine::new(indexer, root.clone());
    let modify = |engine: &mut IncrementalSyncEngine, name: &str, text: &str| {
        fs::write(src.join(name), text).unwrap();
        engine
            .process_batch(&WatchBatch::new(vec![WatchEvent {
                path: src.join(name),
                kind: WatchEventKind::Modify,
            }]))
            .unwrap();
    };
    modify(
        &mut engine,
        "a.rs",
        "pub fn load() {}\npub fn run_a() { load(); load(); }\n",
    );
    assert_eq!(calls(engine.indexer.cozo().unwrap()), all);

    // A removed function takes the calls into it along.
    modify(&mut engine, "a.rs", "pub fn run_a() {}\n");
    assert_eq!(
        calls(engine.indexer.cozo().unwrap()),
        expected(&["src/b.rs:run_b>src/b.rs:load"])
    );

    // And a removed function is gone after a build.
    fs::write(src.join("a.rs"), "pub fn load() {}\n").unwrap();
    index_and_build(&mut engine.indexer);
    let cozo = engine.indexer.cozo().unwrap();
    let gone = cozo
        .run_script("?[id] := *node{id, label: 'run_a'}")
        .unwrap();
    assert!(gone.rows.is_empty(), "{:?}", gone.rows);
    assert_eq!(cozo.graph_refresh_notice(), None);
    drop(engine);

    let (_, err, ok) = run(&root, &["graph", "path", "--from", "run_c", "--to", "load"]);
    assert!(!ok, "{err}");
    for part in ["names 2 symbols", "src/a.rs", "src/b.rs"] {
        assert!(err.contains(part), "{part} missing in {err}");
    }
    let (out, err, ok) = run(
        &root,
        &["graph", "path", "--from", "run_c", "--to", "run_c"],
    );
    assert!(ok, "{out}{err}");
    // An id of an older release counts as its name.
    let old = "urn:ledgerful:symbol:run_c";
    let (out, err, ok) = run(
        &root,
        &["graph", "export", "--format", "graphml", "--entity", old],
    );
    assert!(ok, "{err}");
    assert!(out.contains("urn:ledgerful:symbol:src/c.rs::"), "{out}");
}

#[test]
fn symbol_identity__old_or_unfinished_store__asks_for_a_refresh__slow() {
    let tmp = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(nested_repo_root(tmp.path())).unwrap();
    setup_git_repo(root.as_std_path());
    let state = root.join(".ledgerful").join("state");
    fs::create_dir_all(&state).unwrap();
    let storage = StorageManager::init(state.join("ledger.db").as_std_path()).unwrap();
    let cozo = storage.cozo().expect("cozo");
    assert_eq!(cozo.graph_refresh_notice(), None);

    cozo.run_script(
        "?[id, label, category, risk_score, metadata] <- \
         [['urn:ledgerful:symbol:old_fn', 'old_fn', 'symbol', 0.0, {}]] :put node",
    )
    .unwrap();
    let notice = cozo.graph_refresh_notice().expect("old ids");
    assert!(notice.contains(GRAPH_REFRESH_COMMAND), "{notice}");

    build_native_graph(&storage, cozo, "full", &Config::default()).expect("graph");
    assert_eq!(cozo.graph_refresh_notice(), None);

    // An unfinished build: "no path" and "no hops" say that they may be wrong.
    cozo.run_script("?[key, value] <- [['graph_build', 'building']] :put cozo_meta")
        .unwrap();
    assert!(cozo.graph_refresh_notice().is_some());
    cozo.run_script(
        "?[id, label, category, risk_score, metadata] <- \
         [['x', 'x', 'file', 0.0, {}], ['y', 'y', 'file', 0.0, {}]] :put node",
    )
    .unwrap();
    storage.shutdown().expect("shutdown");
    for to in ["x", "y"] {
        let (out, err, ok) = run(&root, &["graph", "path", "--from", "x", "--to", to]);
        assert!(ok, "{err}");
        assert!(out.is_empty(), "{out}");
        assert!(err.contains(GRAPH_REFRESH_COMMAND), "{to}: {err}");
    }
}

#[test]
fn symbol_identity__test_of_two_functions__is_one_node__slow() {
    let tmp = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(nested_repo_root(tmp.path())).unwrap();
    setup_git_repo(root.as_std_path());
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("lib.rs"),
        "pub fn one() {}\npub fn two() {}\npub fn checks() {}\n",
    )
    .unwrap();
    let state = root.join(".ledgerful").join("state");
    fs::create_dir_all(&state).unwrap();
    let storage = StorageManager::init(state.join("ledger.db").as_std_path()).unwrap();
    let mut indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
    index_and_build(&mut indexer);

    let build = |indexer: &ProjectIndexer| {
        let cozo = indexer.cozo().unwrap();
        build_native_graph(indexer.storage(), cozo, "full", &Config::default()).expect("graph")
    };
    let before = build(&indexer);
    let linked = indexer
        .storage()
        .get_connection()
        .execute(
            "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, \
             tested_file_id, mapping_kind, evidence, last_indexed_at) \
             SELECT t.id, t.file_id, s.id, s.file_id, \
             CASE s.symbol_name WHEN 'one' THEN 'SAME_FILE' ELSE 'IMPORT' END, \
             s.symbol_name, 'now' \
             FROM project_symbols t, project_symbols s \
             WHERE t.symbol_name = 'checks' AND s.symbol_name IN ('one', 'two') \
             ORDER BY s.symbol_name",
            [],
        )
        .unwrap();
    assert_eq!(linked, 2);
    let after = build(&indexer);

    assert_eq!(after.nodes_added, before.nodes_added + 1);
    assert_eq!(after.edges_added, before.edges_added + 2);
    let cozo = indexer.cozo().unwrap();
    let nodes = cozo
        .run_script(
            "?[kind, evidence] := *node{category: 'test', metadata}, \
             kind = get(metadata, 'mapping_kind'), evidence = get(metadata, 'evidence')",
        )
        .unwrap();
    // The greatest kind, not the last row.
    assert_eq!(nodes.rows.len(), 1, "{:?}", nodes.rows);
    assert_eq!(nodes.rows[0][0], cozo::DataValue::from("SAME_FILE"));
    assert_eq!(nodes.rows[0][1], cozo::DataValue::from("one"));
    let edges = cozo
        .run_script(
            "?[source, target] := *edge{source, target}, *node{id: source, category: 'test'}",
        )
        .unwrap();
    assert_eq!(edges.rows.len(), 2, "{:?}", edges.rows);
}
