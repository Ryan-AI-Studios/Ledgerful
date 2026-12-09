//! 0628 RCV: a graph store refused as ambiguous is recovered by the procedure
//! its refusal text documents, through the built CLI, on a tempdir repo.
//!
//! Every path is under `tempfile::tempdir()`; every child runs with a synthetic
//! home, so no real `.ledgerful`, host template or key is touched.

use crate::common::{
    git_add_and_commit, isolated_command, nested_repo_root, setup_git_repo, synthetic_home,
};
use ledgerful::state::storage::StorageManager;
use ledgerful::state::storage_cozo::CozoStorage;
use std::fs;
use std::path::Path;

fn run_index(bin: &str, root: &Path, home: &Path) -> (bool, String) {
    let output = isolated_command(bin, home)
        .args(["index", "--analyze-graph"])
        .current_dir(root)
        .output()
        .expect("run ledgerful index --analyze-graph");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn strings(rows: &cozo::NamedRows) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = rows
        .rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|cell| match cell {
                    cozo::DataValue::Str(s) => s.to_string(),
                    other => format!("{other:?}"),
                })
                .collect()
        })
        .collect();
    out.sort();
    out
}

fn graph_of(path: &Path) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    let st = CozoStorage::new_read_only(path).expect("read-only graph store");
    let nodes = strings(&st.run_script("?[id] := *node{id}").expect("node ids"));
    let edges = strings(
        &st.run_script("?[source, target, relation] := *edge{source, target, relation}")
            .expect("edge keys"),
    );
    (nodes, edges)
}

fn version_of(path: &Path) -> String {
    let st = CozoStorage::new_read_only(path).expect("read-only graph store");
    let rows = st
        .run_script("?[value] := *cozo_meta{key: \"cozo_schema_version\", value: value}")
        .expect("version");
    strings(&rows)
        .first()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or_default()
}

/// Step (2) of the documented procedure, literally: move every `ledger.cozo*`
/// file of the state directory into `cozo-snapshot`, deleting nothing.
fn snapshot_aside(state: &Path) {
    let snapshot = state.join("cozo-snapshot");
    fs::create_dir_all(&snapshot).expect("create cozo-snapshot");
    for entry in fs::read_dir(state).expect("read state dir") {
        let entry = entry.expect("state entry");
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("ledger.cozo") {
            fs::rename(entry.path(), snapshot.join(&name)).expect("move into the snapshot");
        }
    }
}

#[test]
fn refused_store_is_recovered_by_the_documented_procedure() {
    let bin = env!("CARGO_BIN_EXE_ledgerful");
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    let home = synthetic_home(tmp.path());
    setup_git_repo(&root);
    fs::create_dir_all(root.join("src")).expect("src dir");
    fs::write(
        root.join("src").join("lib.rs"),
        "pub fn callee() {}\n\npub fn caller() {\n    callee();\n}\n",
    )
    .expect("lib.rs");
    git_add_and_commit(&root, "fixture");
    let state = root.join(".ledgerful").join("state");
    fs::create_dir_all(&state).expect("state dir");
    drop(StorageManager::init(&state.join("ledger.db")).expect("storage init"));
    let cozo_path = state.join("ledger.cozo");

    // (1) baseline
    let (ok, stderr) = run_index(bin, &root, &home);
    assert!(ok, "rcv: the baseline index must succeed: {stderr}");
    let (baseline_nodes, baseline_edges) = graph_of(&cozo_path);
    let call_edge = baseline_edges.iter().find(|k| {
        k.len() == 3
            && k[0].starts_with("urn:ledgerful:symbol:")
            && k[0].ends_with("caller")
            && k[1].starts_with("urn:ledgerful:symbol:")
            && k[1].ends_with("callee")
            && k[2] == "calls"
    });
    println!("rcv: baseline nodes={baseline_nodes:?}");
    println!("rcv: baseline edges={baseline_edges:?}");
    assert!(
        !baseline_nodes.is_empty() && call_edge.is_some(),
        "rcv: the baseline graph must hold the caller to callee call edge"
    );

    // (2) force the ambiguity: built ids are prefixed, the version says 2
    {
        let st = CozoStorage::new(&cozo_path).expect("open the v3 store");
        st.run_script("?[key, value] <- [[\"cozo_schema_version\", \"2\"]] :put cozo_meta")
            .expect("put version 2");
        st.shutdown();
    }
    let before = fs::read(&cozo_path).expect("store bytes");

    // (3) refused through the CLI, store untouched
    let (ok, stderr) = run_index(bin, &root, &home);
    println!("rcv: refusal stderr={stderr}");
    assert!(!ok, "rcv: the index must be refused");
    // The report handler may wrap and frame long lines: compare without
    // whitespace and frame characters.
    let flat: String = stderr
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '│' | '×' | '╰' | '├' | '─'))
        .collect();
    assert!(
        flat.contains("refusingtomigrate") && flat.contains("index--analyze-graph"),
        "rcv: the refusal must say so and name the recovery: {stderr}"
    );
    assert!(
        fs::read(&cozo_path).expect("store bytes") == before,
        "rcv: the refused store must be byte-identical"
    );

    // (4) the documented procedure
    snapshot_aside(&state);
    let snapshot_store = state.join("cozo-snapshot").join("ledger.cozo");
    assert!(!cozo_path.exists(), "rcv: ledger.cozo is moved aside");
    assert!(
        fs::read(&snapshot_store).expect("snapshot bytes") == before,
        "rcv: the snapshot holds the refused store byte for byte"
    );

    // (5) recovery
    let (ok, stderr) = run_index(bin, &root, &home);
    assert!(ok, "rcv: the rebuild must succeed: {stderr}");
    let (nodes, edges) = graph_of(&cozo_path);
    assert_eq!(
        nodes, baseline_nodes,
        "rcv: the rebuilt node ids equal the baseline"
    );
    assert_eq!(
        edges, baseline_edges,
        "rcv: the rebuilt edge keys equal the baseline"
    );
    let st = CozoStorage::new_read_only(&cozo_path).expect("rebuilt store");
    let entries = st
        .run_script("?[id] := *ledger_entry{id}")
        .expect("ledger_entry rows");
    assert!(
        entries.rows.is_empty(),
        "rcv: the rebuilt store has no ledger_entry rows"
    );
    drop(st);

    // (6) the snapshot is preserved
    assert_eq!(
        version_of(&snapshot_store),
        "2",
        "rcv: the snapshot keeps version 2"
    );
    let (snapshot_nodes, _) = graph_of(&snapshot_store);
    assert_eq!(
        snapshot_nodes, baseline_nodes,
        "rcv: the snapshot keeps the baseline node ids"
    );
}
