//! 0628: the Cozo v2 to v3 schema migration against partial, stale, lossy and
//! ambiguous stores, and the open guard around it.
//!
//! Every store is in memory or under `tempfile::tempdir()`; nothing here opens
//! a real `.ledgerful`. Fixtures are hand-built states, not captured stores.
//! Two Cozo instances on one file in one process are not two processes: the
//! cross-process claim of the guard rests on the `flock` / `LockFileEx`
//! semantics of `fs4`.

use super::migration_hooks::{self, Point};
use super::queries::{CREATE_EDGE_TABLE, CREATE_NODE_TABLE};
use crate::platform::urn::build_urn;
use crate::state::graph_kinds::NodeKind;
use crate::state::storage_cozo::CozoStorage;
use cozo::{DataValue, DbInstance, JsonData, NamedRows, ScriptMutability, TransactionPayload};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

const FAULT: &str = "zz_fault_0628";
const HANG: Duration = Duration::from_secs(60);
/// `urn:ledgerful:` followed by U+10FFFF and `x`: it starts with the prefix
/// but sorts after the bound the pinned planner derives for `starts_with`.
const BOUNDARY: &str = "urn:ledgerful:\u{10FFFF}x";
const PROBE_DEFAULT_NODES: usize = 2000;

/// The index that older releases created; existing stores still have it.
const OLDER_FTS_INDEX: &str = "::fts create node:fts_idx {extractor: label, tokenizer: Simple}";
const PUT_NODES: &str = "?[id, label, category, risk_score, metadata] <- $batch :put node";
const PUT_EDGES: &str =
    "?[source, target, relation, confidence, provenance_id] <- $batch :put edge";
const READ_NODES: &str = "?[id, label, category, risk_score, metadata] := *node{id, label, category, risk_score, metadata}";
const READ_EDGES: &str = "?[source, target, relation, confidence, provenance_id] := *edge{source, target, relation, confidence, provenance_id}";

// ---- fixtures --------------------------------------------------------------------

type NodeIn = (String, String, String, f64, Json);
type EdgeIn = (String, String, String, f64, String);

#[derive(Clone, Debug, Default)]
struct V2Fixture {
    nodes: Vec<NodeIn>,
    edges: Vec<EdgeIn>,
}

fn n(id: &str, label: &str, category: &str, risk: f64, meta: Json) -> NodeIn {
    (
        id.to_string(),
        label.to_string(),
        category.to_string(),
        risk,
        meta,
    )
}

fn e(source: &str, target: &str, relation: &str, confidence: f64, prov: &str) -> EdgeIn {
    (
        source.to_string(),
        target.to_string(),
        relation.to_string(),
        confidence,
        prov.to_string(),
    )
}

fn v2_standard() -> V2Fixture {
    V2Fixture {
        nodes: vec![
            n("src/a.rs", "a.rs", "file", 0.25, json!({"lang": "rust"})),
            n("src/b.rs", "b.rs", "file", 0.5, json!({})),
            n("a::f", "f", "symbol", 1.0, json!({"kind": "fn"})),
            n("a::g", "g", "code", 0.0, json!({})),
        ],
        edges: vec![
            e("src/a.rs", "src/b.rs", "imports", 0.9, "prov-1"),
            e("a::f", "a::g", "calls", 1.0, "prov-2"),
            e("a::g", "a::f", "call", 0.5, ""),
        ],
    }
}

/// Round-4 finding 1: arrays and scalars are carried through unchanged; only
/// objects gain `schema_version`.
fn v2_non_object_metadata() -> V2Fixture {
    V2Fixture {
        nodes: vec![
            n("n/arr.rs", "arr", "file", 0.1, json!(["x", 1])),
            n("n/str.rs", "str", "file", 0.2, json!("s")),
            n("n/num.rs", "num", "file", 0.3, json!(7)),
            n("n/bool.rs", "bool", "file", 0.4, json!(true)),
            n("n/obj.rs", "obj", "file", 0.5, json!({"k": "v"})),
        ],
        edges: Vec::new(),
    }
}

/// Two rows normalizing to one URN (`src/a.rs` and `src\a.rs`; `a/s.rs` and
/// `a\s.rs` as edge sources) with `fillers` rows whose keys sort between them
/// (`/` is 0x2F, `\` is 0x5C), so the pair falls into different 200-row chunks.
fn collide_fixture(fillers: usize) -> V2Fixture {
    collide_fixture_ordered(fillers, true)
}

/// As [`collide_fixture`], with the winner on the slash key or on the
/// backslash key.
fn collide_fixture_ordered(fillers: usize, winner_on_slash: bool) -> V2Fixture {
    let (slash_label, back_label) = if winner_on_slash {
        ("slash", "backslash")
    } else {
        ("a-slash", "backslash")
    };
    let (slash_edge, back_edge) = if winner_on_slash {
        ((0.9, "prov-z"), (0.1, "prov-a"))
    } else {
        ((0.1, "prov-a"), (0.9, "prov-z"))
    };
    let mut nodes = vec![
        n("src/a.rs", slash_label, "file", 0.5, json!({})),
        n("src\\a.rs", back_label, "file", 0.5, json!({})),
    ];
    let mut edges = vec![
        e("a/s.rs", "t.rs", "imports", slash_edge.0, slash_edge.1),
        e("a\\s.rs", "t.rs", "imports", back_edge.0, back_edge.1),
    ];
    for i in 0..fillers {
        nodes.push(n(&format!("src/f{i:03}.rs"), "f", "file", 0.0, json!({})));
        edges.push(e(&format!("a/t{i:03}.rs"), "t.rs", "imports", 0.5, "p"));
    }
    V2Fixture { nodes, edges }
}

fn s(v: &str) -> DataValue {
    DataValue::Str(v.into())
}

fn node_cells(row: &NodeIn) -> DataValue {
    DataValue::List(Box::new(vec![
        s(&row.0),
        s(&row.1),
        s(&row.2),
        DataValue::from(row.3),
        DataValue::Json(Box::new(JsonData(row.4.clone()))),
    ]))
}

fn edge_cells(row: &EdgeIn) -> DataValue {
    DataValue::List(Box::new(vec![
        s(&row.0),
        s(&row.1),
        s(&row.2),
        DataValue::from(row.3),
        s(&row.4),
    ]))
}

fn batch(rows: Vec<DataValue>) -> BTreeMap<String, DataValue> {
    let mut params = BTreeMap::new();
    params.insert("batch".to_string(), DataValue::List(Box::new(rows)));
    params
}

fn put_nodes(st: &CozoStorage, nodes: &[NodeIn]) {
    for chunk in nodes.chunks(5000) {
        st.run_script_with_params(
            PUT_NODES,
            batch(chunk.iter().map(node_cells).collect()),
            ScriptMutability::Mutable,
        )
        .expect("put nodes");
    }
}

fn put_edges(st: &CozoStorage, edges: &[EdgeIn]) {
    for chunk in edges.chunks(5000) {
        st.run_script_with_params(
            PUT_EDGES,
            batch(chunk.iter().map(edge_cells).collect()),
            ScriptMutability::Mutable,
        )
        .expect("put edges");
    }
}

fn set_version(st: &CozoStorage, version: &str) {
    st.run_script(&format!(
        "?[key, value] <- [[\"cozo_schema_version\", \"{version}\"]] :put cozo_meta"
    ))
    .expect("put version");
}

fn seed_v2(st: &CozoStorage, fx: &V2Fixture) {
    put_nodes(st, &fx.nodes);
    put_edges(st, &fx.edges);
    set_version(st, "2");
}

fn store_with(fx: &V2Fixture) -> CozoStorage {
    let st = CozoStorage::new_in_memory().expect("in-memory store");
    seed_v2(&st, fx);
    st
}

// ---- dumps and the independent expectation ---------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Dump {
    nodes: Vec<NodeIn>,
    edges: Vec<EdgeIn>,
    version: String,
}

fn cell_str(v: &DataValue) -> String {
    match v {
        DataValue::Str(text) => text.to_string(),
        other => panic!("expected a string cell, got {other:?}"),
    }
}

fn cell_f64(v: &DataValue) -> f64 {
    v.get_float()
        .unwrap_or_else(|| panic!("expected a number cell, got {v:?}"))
}

fn cell_json(v: &DataValue) -> Json {
    match v {
        DataValue::Json(j) => j.0.clone(),
        other => panic!("expected a JSON cell, got {other:?}"),
    }
}

fn node_rows(rows: &NamedRows) -> Vec<NodeIn> {
    let mut out: Vec<NodeIn> = rows
        .rows
        .iter()
        .map(|r| {
            (
                cell_str(&r[0]),
                cell_str(&r[1]),
                cell_str(&r[2]),
                cell_f64(&r[3]),
                cell_json(&r[4]),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn edge_rows(rows: &NamedRows) -> Vec<EdgeIn> {
    let mut out: Vec<EdgeIn> = rows
        .rows
        .iter()
        .map(|r| {
            (
                cell_str(&r[0]),
                cell_str(&r[1]),
                cell_str(&r[2]),
                cell_f64(&r[3]),
                cell_str(&r[4]),
            )
        })
        .collect();
    out.sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
    out
}

fn dump(st: &CozoStorage) -> Dump {
    let relations = st.get_relations().expect("relations");
    let has = |name: &str| relations.iter().any(|r| r == name);
    let nodes = if has("node") {
        node_rows(&st.run_script(READ_NODES).expect("read nodes"))
    } else {
        Vec::new()
    };
    let edges = if has("edge") {
        edge_rows(&st.run_script(READ_EDGES).expect("read edges"))
    } else {
        Vec::new()
    };
    let version = if has("cozo_meta") {
        st.run_script("?[value] := *cozo_meta{key: \"cozo_schema_version\", value: value}")
            .expect("read version")
            .rows
            .first()
            .and_then(|r| r.first())
            .map(cell_str)
            .unwrap_or_else(|| "<no row>".to_string())
    } else {
        "<no cozo_meta>".to_string()
    };
    Dump {
        nodes,
        edges,
        version,
    }
}

fn node_kind(category: &str) -> NodeKind {
    match category {
        "symbol" | "code" => NodeKind::Symbol,
        _ => NodeKind::File,
    }
}

fn v3_meta(meta: &Json) -> Json {
    let mut meta = meta.clone();
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("schema_version".to_string(), json!("v1"));
    }
    meta
}

fn node_order(a: &NodeIn, b: &NodeIn) -> std::cmp::Ordering {
    a.1.cmp(&b.1)
        .then_with(|| a.2.cmp(&b.2))
        .then_with(|| a.3.total_cmp(&b.3))
        .then_with(|| a.4.to_string().cmp(&b.4.to_string()))
}

fn edge_order(a: &EdgeIn, b: &EdgeIn) -> std::cmp::Ordering {
    a.3.total_cmp(&b.3).then_with(|| a.4.cmp(&b.4))
}

/// The v3 rows of a v2 fixture, computed without `init.rs`: ids from
/// `build_urn`, kinds and relations by the documented guesses, provenance
/// verbatim, and for rows that collide on a new key the greatest converted row
/// (`oracle_winner`, the page-size-independent rule of D-E).
fn expected_v3(fx: &V2Fixture) -> Dump {
    let mut nodes: BTreeMap<String, NodeIn> = BTreeMap::new();
    for (id, label, category, risk, meta) in &fx.nodes {
        let kind = node_kind(category);
        let row = (
            build_urn(kind, id),
            label.clone(),
            kind.to_string(),
            *risk,
            v3_meta(meta),
        );
        oracle_winner(&mut nodes, row.0.clone(), row, node_order);
    }
    let mut edges: BTreeMap<(String, String, String), EdgeIn> = BTreeMap::new();
    for (source, target, relation, confidence, prov) in &fx.edges {
        let calls = relation == "calls" || relation == "call";
        let kind = if calls {
            NodeKind::Symbol
        } else {
            NodeKind::File
        };
        let new_relation = if calls { "calls" } else { "depends_on" };
        let row = (
            build_urn(kind, source),
            build_urn(kind, target),
            new_relation.to_string(),
            *confidence,
            prov.clone(),
        );
        let key = (row.0.clone(), row.1.clone(), row.2.clone());
        oracle_winner(&mut edges, key, row, edge_order);
    }
    Dump {
        nodes: nodes.into_values().collect(),
        edges: edges.into_values().collect(),
        version: "3".to_string(),
    }
}

/// Keep the greater of the row already at `key` and `row`.
fn oracle_winner<K: Ord, R>(
    map: &mut BTreeMap<K, R>,
    key: K,
    row: R,
    order: fn(&R, &R) -> std::cmp::Ordering,
) {
    let keep_seen = map
        .get(&key)
        .is_some_and(|seen| order(seen, &row) != std::cmp::Ordering::Less);
    if !keep_seen {
        map.insert(key, row);
    }
}

/// One uncontended migration of an identically seeded in-memory twin, by the
/// code at this commit (P19).
fn reference_dump(fx: &V2Fixture) -> Dump {
    let st = store_with(fx);
    st.migrate_cozo_schema().expect("reference migration");
    dump(&st)
}

/// The error's message chain, joined. Never the rendered report, whose
/// handler may wrap long lines.
fn report_text(e: &miette::Report) -> String {
    e.chain()
        .map(|cause| cause.to_string())
        .collect::<Vec<_>>()
        .join(": ")
}

fn err_text<T>(result: miette::Result<T>) -> Option<String> {
    match result {
        Ok(_) => None,
        Err(e) => Some(report_text(&e)),
    }
}

// ---- on-disk shapes --------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Place {
    NodeId,
    EdgeSource,
    EdgeTarget,
}

#[derive(Clone, Copy, Debug)]
enum Offender {
    Clean,
    LegacyNode,
    Boundary(Place),
}

#[derive(Clone, Copy, Debug)]
enum Shape {
    MissingRelations { with_edge: bool },
    V1,
    NoMeta,
}

fn put_offender(st: &CozoStorage, offender: Offender) {
    match offender {
        Offender::Clean => {}
        Offender::LegacyNode => put_nodes(
            st,
            &[n(
                "urn:ledgerful:legacy.rs",
                "legacy.rs",
                "file",
                0.0,
                json!({}),
            )],
        ),
        Offender::Boundary(Place::NodeId) => {
            put_nodes(st, &[n(BOUNDARY, "boundary", "file", 0.0, json!({}))]);
        }
        Offender::Boundary(Place::EdgeSource) => {
            put_edges(st, &[e(BOUNDARY, "src/b.rs", "imports", 1.0, "p")]);
        }
        Offender::Boundary(Place::EdgeTarget) => {
            put_edges(st, &[e("src/a.rs", BOUNDARY, "owns", 1.0, "p")]);
        }
    }
}

const LEDGER_ENTRY_ROWS: &str = "?[id, tx_id, category, entry_type, entity_normalized, change_type, summary, reason, committed_at, is_breaking, verification_status, trace_id, signature, public_key, risk, related_tickets] <- [[1, \"tx-1\", \"BUGFIX\", \"COMMIT\", \"src/a.rs\", \"MODIFY\", \"s1\", \"r1\", \"2026-01-01T00:00:00Z\", false, \"none\", \"tr-1\", \"\", \"\", \"Low\", \"[]\"], [2, \"tx-2\", \"BUGFIX\", \"COMMIT\", \"src/b.rs\", \"MODIFY\", \"s2\", \"r2\", \"2026-01-02T00:00:00Z\", false, \"none\", \"tr-2\", \"\", \"\", \"Low\", \"[]\"]] :put ledger_entry";

/// Builds an on-disk store: a fresh store through the public constructor, the
/// standard v2 rows, the offender, then the shape. Returns the store path and
/// the sorted relation list (the pre-state). The store is shut down.
fn on_disk_store(dir: &Path, shape: Shape, offender: Offender) -> (PathBuf, Vec<String>) {
    let path = dir.join("ledger.cozo");
    let st = CozoStorage::new(&path).expect("fresh on-disk store");
    seed_v2(&st, &v2_standard());
    put_offender(&st, offender);
    match shape {
        Shape::MissingRelations { with_edge } => {
            let mut gone = vec![
                "service_roots",
                "service_dependencies",
                "ledger_link",
                "project_symbol",
                "ledger_entry",
            ];
            if !with_edge {
                gone.push("edge");
            }
            for relation in gone {
                st.run_script(&format!("::remove {relation}"))
                    .expect("remove relation");
            }
        }
        Shape::V1 => {
            st.run_script(LEDGER_ENTRY_ROWS).expect("ledger rows");
            set_version(&st, "1");
        }
        Shape::NoMeta => {
            st.run_script("::remove cozo_meta")
                .expect("remove cozo_meta");
        }
    }
    let mut relations = st.get_relations().expect("relations");
    relations.sort();
    st.shutdown();
    (path, relations)
}

fn store_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("read store file")
}

fn dir_names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn assert_public_refusal(
    label: &str,
    dir: &Path,
    path: &Path,
    relations_before: &[String],
    version_before: &str,
) {
    let before = store_bytes(path);
    let text = err_text(CozoStorage::new(path));
    assert!(
        text.is_some(),
        "{label}: the public open must refuse a pre-v3 store holding urn-shaped ids"
    );
    let text = text.unwrap_or_default();
    assert!(
        text.contains("refusing to migrate"),
        "{label}: the refusal must say so, got: {text}"
    );
    assert!(
        store_bytes(path) == before,
        "{label}: the refused store file must be byte-identical"
    );
    let allowed: BTreeSet<String> = ["ledger.cozo", "ledger.cozo.open.lock"]
        .iter()
        .map(|name| name.to_string())
        .collect();
    let names = dir_names(dir);
    assert!(
        names.is_subset(&allowed),
        "{label}: no other file may be left beside the store, got {names:?}"
    );
    let reader = CozoStorage::new_read_only(path).expect("read-only reopen");
    let mut relations = reader.get_relations().expect("relations");
    relations.sort();
    assert_eq!(
        relations, relations_before,
        "{label}: no relation may have been created or removed"
    );
    assert_eq!(
        dump(&reader).version,
        version_before,
        "{label}: the version must be unchanged"
    );
}

fn assert_refused(label: &str, st: &CozoStorage) {
    let before = dump(st);
    let text = err_text(st.migrate_cozo_schema());
    assert!(
        text.is_some(),
        "{label}: a pre-v3 store holding urn-shaped ids must be refused"
    );
    let text = text.unwrap_or_default();
    assert!(
        text.contains("refusing to migrate"),
        "{label}: the refusal must say so, got: {text}"
    );
    assert!(
        dump(st) == before,
        "{label}: a refused migration must leave the store unchanged"
    );
}

fn urn_file(id: &str) -> String {
    build_urn(NodeKind::File, id)
}

// ---- controls and reds of C3 ------------------------------------------------------

#[test]
fn v2_to_v3_single_pass_ids_and_relations() {
    let fx = v2_standard();
    let st = store_with(&fx);
    st.migrate_cozo_schema().expect("migration");
    let got = dump(&st);
    let want = expected_v3(&fx);
    let ids = |d: &Dump| d.nodes.iter().map(|r| r.0.clone()).collect::<Vec<_>>();
    let keys = |d: &Dump| {
        d.edges
            .iter()
            .map(|r| (r.0.clone(), r.1.clone(), r.2.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&got), ids(&want), "i3: node ids are the build_urn set");
    assert_eq!(
        keys(&got),
        keys(&want),
        "i3: edge keys are the expected set"
    );
    assert_eq!(got.version, "3", "i3: the version is 3");
}

#[test]
fn v2_to_v3_preserves_full_row_contents() {
    let fx = v2_standard();
    let st = store_with(&fx);
    st.migrate_cozo_schema().expect("migration");
    let got = dump(&st);
    let want = expected_v3(&fx);
    assert!(
        got == want,
        "q1: migrated rows must equal the expected v3 rows\n got: {got:?}\nwant: {want:?}"
    );
}

#[test]
fn v2_to_v3_keeps_non_object_metadata() {
    let fx = v2_non_object_metadata();
    let st = store_with(&fx);
    st.migrate_cozo_schema().expect("migration");
    let got = dump(&st);
    let want = expected_v3(&fx);
    assert!(
        got.nodes == want.nodes,
        "nom: non-object metadata must be carried through and objects gain schema_version\n got: {:?}\nwant: {:?}",
        got.nodes,
        want.nodes
    );
}

fn fault_at(point: Point, label: &str) {
    let st = store_with(&v2_standard());
    let before = dump(&st);
    // Built before the fault hook is installed: the fixture's own open migrates.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let disk_before = dump(&CozoStorage::new_read_only(&path).expect("reader before"));
    let _hook = migration_hooks::install(move |p| {
        if p == point {
            Err(miette::miette!("{FAULT}"))
        } else {
            Ok(())
        }
    });
    let text = err_text(st.migrate_cozo_schema());
    assert!(text.is_some(), "{label}: the migration must fail");
    let text = text.unwrap_or_default();
    assert!(
        text.contains(FAULT),
        "{label}: the failure must be the injected fault, got: {text}"
    );
    let after = dump(&st);
    assert!(
        after == before && after.version == "2",
        "{label}: a failed migration must leave the v2 store unchanged\n got: {after:?}"
    );

    // The same fault through the public open of an on-disk store, then a
    // read-only reopen after the failed open returned.
    let text = err_text(CozoStorage::new(&path)).unwrap_or_default();
    assert!(
        text.contains(FAULT),
        "{label}: the on-disk open must fail on the injected fault, got: {text}"
    );
    let disk_after = dump(&CozoStorage::new_read_only(&path).expect("reader after"));
    assert!(
        disk_after == disk_before && disk_after.version == "2",
        "{label}: a failed on-disk migration must leave the v2 store unchanged\n got: {disk_after:?}"
    );
}

#[test]
fn v2_to_v3_fault_after_nodes_leaves_v2_store_unchanged() {
    fault_at(Point::AfterNodes, "a1a");
}

#[test]
fn v2_to_v3_fault_after_edges_leaves_v2_store_unchanged() {
    fault_at(Point::AfterEdges, "a1b");
}

#[test]
fn refuses_graph_already_migrated_then_version_reset() {
    let st = store_with(&v2_standard());
    st.migrate_cozo_schema().expect("first migration");
    set_version(&st, "2");
    assert_refused("i1a", &st);
}

#[test]
fn refuses_nodes_put_but_plain_not_removed() {
    let fx = v2_standard();
    let mut nodes = fx.nodes.clone();
    nodes.extend(expected_v3(&fx).nodes);
    let st = CozoStorage::new_in_memory().expect("store");
    seed_v2(
        &st,
        &V2Fixture {
            nodes,
            edges: fx.edges.clone(),
        },
    );
    assert_refused("i2a", &st);
}

#[test]
fn refuses_urn_nodes_with_plain_and_urn_edges() {
    let fx = v2_standard();
    let want = expected_v3(&fx);
    let mut edges = fx.edges.clone();
    edges.extend(want.edges.clone());
    let st = CozoStorage::new_in_memory().expect("store");
    seed_v2(
        &st,
        &V2Fixture {
            nodes: want.nodes,
            edges,
        },
    );
    assert_refused("i2b", &st);
}

#[test]
fn refuses_edge_with_both_endpoints_urn_shaped() {
    let st = store_with(&v2_standard());
    put_edges(
        &st,
        &[e(
            &urn_file("src/a.rs"),
            &urn_file("src/b.rs"),
            "owns",
            1.0,
            "p",
        )],
    );
    assert_refused("i5", &st);
}

#[test]
fn refuses_legacy_node_id_that_looks_like_a_urn() {
    let st = store_with(&v2_standard());
    put_offender(&st, Offender::LegacyNode);
    assert_refused("amb", &st);
}

#[test]
fn refuses_mixed_edge_source_urn_target_plain() {
    let st = store_with(&v2_standard());
    put_edges(
        &st,
        &[e(&urn_file("src/a.rs"), "src/b.rs", "imports", 1.0, "p")],
    );
    assert_refused("mx1", &st);
}

#[test]
fn refuses_mixed_edge_target_urn_source_plain() {
    let st = store_with(&v2_standard());
    put_edges(
        &st,
        &[e("src/a.rs", &urn_file("src/b.rs"), "imports", 1.0, "p")],
    );
    assert_refused("mx2", &st);
}

#[test]
fn public_open_refuses_missing_relations_store_byte_untouched() {
    for with_edge in [true, false] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, relations) = on_disk_store(
            dir.path(),
            Shape::MissingRelations { with_edge },
            Offender::LegacyNode,
        );
        assert_public_refusal("pub1", dir.path(), &path, &relations, "2");
    }
}

#[test]
fn public_open_refuses_v1_store_byte_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, relations) = on_disk_store(dir.path(), Shape::V1, Offender::LegacyNode);
    assert_public_refusal("pub2", dir.path(), &path, &relations, "1");
}

#[test]
fn public_open_refuses_store_without_cozo_meta_byte_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, relations) = on_disk_store(dir.path(), Shape::NoMeta, Offender::LegacyNode);
    assert_public_refusal("pub3", dir.path(), &path, &relations, "<no cozo_meta>");
}

#[test]
fn public_open_refuses_prefixed_id_at_the_unicode_boundary_byte_untouched() {
    for place in [Place::NodeId, Place::EdgeSource, Place::EdgeTarget] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, relations) = on_disk_store(
            dir.path(),
            Shape::MissingRelations { with_edge: true },
            Offender::Boundary(place),
        );
        assert_public_refusal("pub4", dir.path(), &path, &relations, "2");
    }
}

#[test]
fn backend_open_of_an_existing_store_is_byte_neutral() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _) = on_disk_store(
        dir.path(),
        Shape::MissingRelations { with_edge: true },
        Offender::LegacyNode,
    );
    let before = store_bytes(&path);
    let db = super::init::initialize_instance(&path, false).expect("backend open");
    drop(db);
    let after = store_bytes(&path);
    println!(
        "byt: bytes_before={} bytes_after={} equal={}",
        before.len(),
        after.len(),
        before == after
    );
    assert!(
        after == before,
        "byt: the backend open alone must leave the store bytes unchanged"
    );
    assert!(
        !dir.path().join("ledger.cozo-journal").exists(),
        "byt: no journal may remain"
    );
}

#[test]
fn v1_store_without_urn_ids_still_migrates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _) = on_disk_store(dir.path(), Shape::V1, Offender::Clean);
    let st = CozoStorage::new(&path).expect("v1ok: a clean v1 store must still migrate");
    let got = dump(&st);
    assert_eq!(got.version, "3", "v1ok: the version is 3");
    let ids: Vec<String> = got.nodes.iter().map(|r| r.0.clone()).collect();
    let want: Vec<String> = expected_v3(&v2_standard())
        .nodes
        .iter()
        .map(|r| r.0.clone())
        .collect();
    assert_eq!(ids, want, "v1ok: node ids are the build_urn set");
    let entries = st
        .run_script("?[count(id)] := *ledger_entry{id}")
        .expect("count ledger_entry");
    let count = entries
        .rows
        .first()
        .and_then(|r| r.first())
        .and_then(DataValue::get_int);
    assert_eq!(count, Some(2), "v1ok: ledger_entry keeps its two rows");
}

#[test]
fn v2_to_v3_collision_across_chunks_keeps_the_greatest_row() {
    let fx = collide_fixture(250);
    let want = expected_v3(&fx);
    let st = store_with(&fx);
    st.migrate_cozo_schema().expect("migration");
    let got = dump(&st);
    let node_key = urn_file("src/a.rs");
    let edge_key = urn_file("a/s.rs");
    let node = got.nodes.iter().find(|r| r.0 == node_key);
    let edge = got.edges.iter().find(|r| r.0 == edge_key);
    let want_node = want.nodes.iter().find(|r| r.0 == node_key);
    let want_edge = want.edges.iter().find(|r| r.0 == edge_key);
    let label = node.map(|r| r.1.clone()).unwrap_or_default();
    let confidence = edge.map(|r| r.3).unwrap_or(f64::NAN);
    println!("col: kept node {node:?} and edge {edge:?}");
    assert!(
        got.nodes.len() == 251
            && got.edges.len() == 251
            && node.is_some()
            && node == want_node
            && edge.is_some()
            && edge == want_edge,
        "col: the greatest converted row must win a collision that spans 200-row chunks, got {label} and {confidence}"
    );
}

// ---- R1: a stale second opener ---------------------------------------------------

#[derive(Debug)]
enum Ev {
    ARead(u32),
    BRead(u32),
    BContended,
    ADone(Result<(), String>),
    BDone(Result<(), String>),
}

/// Releases every blocked worker when dropped, so a failing assertion in the
/// test thread never leaves a worker blocked in `recv`.
struct ReleaseOnDrop(Vec<mpsc::Sender<()>>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        for sender in &self.0 {
            let _ = sender.send(());
        }
    }
}

fn wait_for(rx: &mpsc::Receiver<Ev>, step: &str) -> Ev {
    rx.recv_timeout(HANG)
        .unwrap_or_else(|err| panic!("hang guard at step '{step}': {err}"))
}

fn open_result(path: &Path) -> Result<(), String> {
    CozoStorage::new(path)
        .map(|_| ())
        .map_err(|err| report_text(&err))
}

fn v2_on_disk(dir: &Path, fx: &V2Fixture) -> PathBuf {
    let path = dir.join("ledger.cozo");
    let st = CozoStorage::new(&path).expect("fresh on-disk store");
    seed_v2(&st, fx);
    st.shutdown();
    path
}

#[test]
fn stale_second_opener_does_not_remigrate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let (ev_tx, ev_rx) = mpsc::channel::<Ev>();
    let (rel_a_tx, rel_a_rx) = mpsc::channel::<()>();
    let (rel_b_tx, rel_b_rx) = mpsc::channel::<()>();
    let _release = ReleaseOnDrop(vec![rel_a_tx.clone(), rel_b_tx.clone()]);

    let thread_a = {
        let ev = ev_tx.clone();
        let path = path.clone();
        std::thread::spawn(move || {
            let hook_ev = ev.clone();
            let _hook = migration_hooks::install(move |point| {
                if let Point::VersionRead(v) = point {
                    let _ = hook_ev.send(Ev::ARead(v));
                    let _ = rel_a_rx.recv_timeout(HANG);
                }
                Ok(())
            });
            let _ = ev.send(Ev::ADone(open_result(&path)));
        })
    };
    let a_seen = match wait_for(&ev_rx, "A reads the version") {
        Ev::ARead(v) => v,
        other => panic!("r1: unexpected event {other:?}"),
    };

    let thread_b = {
        let ev = ev_tx.clone();
        let path = path.clone();
        std::thread::spawn(move || {
            let hook_ev = ev.clone();
            let _hook = migration_hooks::install(move |point| {
                match point {
                    Point::VersionRead(v) => {
                        let _ = hook_ev.send(Ev::BRead(v));
                        let _ = rel_b_rx.recv_timeout(HANG);
                    }
                    Point::GuardContended => {
                        let _ = hook_ev.send(Ev::BContended);
                    }
                    _ => {}
                }
                Ok(())
            });
            let _ = ev.send(Ev::BDone(open_result(&path)));
        })
    };
    let mut b_seen: Option<u32> = match wait_for(&ev_rx, "B reaches its next point") {
        Ev::BRead(v) => Some(v),
        Ev::BContended => None,
        other => panic!("r1: unexpected event {other:?}"),
    };

    rel_a_tx.send(()).expect("release A");
    let a_result = loop {
        match wait_for(&ev_rx, "A finishes") {
            Ev::ADone(result) => break result,
            Ev::BRead(v) => b_seen = Some(v),
            Ev::BContended => {}
            other => panic!("r1: unexpected event {other:?}"),
        }
    };
    rel_b_tx.send(()).expect("release B");
    let b_result = loop {
        match wait_for(&ev_rx, "B finishes") {
            Ev::BDone(result) => break result,
            Ev::BRead(v) => b_seen = Some(v),
            Ev::BContended => {}
            other => panic!("r1: unexpected event {other:?}"),
        }
    };
    thread_a.join().expect("thread A");
    thread_b.join().expect("thread B");

    assert_eq!(
        b_seen,
        Some(3),
        "r1: the second opener must observe version 3 after the first finished"
    );
    assert_eq!(
        a_seen, 2,
        "r1: the first opener must have started from version 2"
    );
    assert!(
        a_result.is_ok() && b_result.is_ok(),
        "r1: both opens must succeed: {a_result:?} {b_result:?}"
    );
    let reader = CozoStorage::new_read_only(&path).expect("read-only reopen");
    let got = dump(&reader);
    assert!(
        got == reference_dump(&v2_standard()) && got.version == "3",
        "r1: stale second opener must leave exactly the migrated rows\n got: {got:?}"
    );
    assert!(
        got == expected_v3(&v2_standard()),
        "r1: the migrated rows keep their provenance verbatim"
    );
}

// ---- C4: the open guard -----------------------------------------------------------

fn sidecar_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().expect("file name").to_os_string();
    name.push(".open.lock");
    path.with_file_name(name)
}

/// A separate handle on the sidecar tries the lock: `Ok(false)` means another
/// handle holds it. The probe's own lock is released when it returns.
fn probe_lock(path: &Path) -> std::io::Result<bool> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(sidecar_of(path))?;
    fs4::fs_std::FileExt::try_lock_exclusive(&file)
}

type Seen = std::rc::Rc<std::cell::RefCell<Vec<Point>>>;

/// Records every point fired on this thread.
fn record_points() -> (Seen, migration_hooks::Installed) {
    let seen: Seen = Default::default();
    let sink = seen.clone();
    let installed = migration_hooks::install(move |point| {
        sink.borrow_mut().push(point);
        Ok(())
    });
    (seen, installed)
}

fn is_guard_point(point: &Point) -> bool {
    matches!(point, Point::GuardHeld | Point::GuardContended)
}

#[test]
fn guard_is_held_across_initialization_and_migration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let probes: std::rc::Rc<std::cell::RefCell<Vec<(String, bool)>>> = Default::default();
    let sink = probes.clone();
    let probe_path = path.clone();
    let _hook = migration_hooks::install(move |point| {
        let tag = match point {
            Point::GuardHeld => "held",
            Point::VersionRead(_) => "version-read",
            _ => return Ok(()),
        };
        let free = probe_lock(&probe_path).expect("probe the sidecar");
        sink.borrow_mut().push((tag.to_string(), free));
        Ok(())
    });
    CozoStorage::new(&path).expect("g1: open");
    let probes = probes.borrow().clone();
    assert_eq!(
        probes,
        vec![
            ("held".to_string(), false),
            ("version-read".to_string(), false)
        ],
        "g1: the guard must be held at GuardHeld and at VersionRead"
    );
}

#[test]
fn fresh_store_creation_is_guarded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let facts: std::rc::Rc<std::cell::RefCell<Vec<(bool, bool)>>> = Default::default();
    let sink = facts.clone();
    let probe_path = path.clone();
    let _hook = migration_hooks::install(move |point| {
        if point == Point::GuardHeld {
            sink.borrow_mut()
                .push((probe_path.exists(), sidecar_of(&probe_path).exists()));
        }
        Ok(())
    });
    CozoStorage::new(&path).expect("g2: open");
    assert_eq!(
        facts.borrow().clone(),
        vec![(false, true)],
        "g2: the guard must be held, with its sidecar, before the store file exists"
    );
}

#[test]
fn guard_is_released_when_open_returns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let st = CozoStorage::new(&path).expect("g3: open");
    let names = dir_names(dir.path());
    println!("g3: state directory after a writable open: {names:?}");
    assert!(
        probe_lock(&path).expect("probe"),
        "g3: the guard must be free while the store is still open"
    );
    assert!(
        sidecar_of(&path).exists(),
        "g3: the sidecar must remain after the open"
    );
    assert!(
        names.contains("ledger.cozo") && names.contains("ledger.cozo.open.lock"),
        "g3: the store and its sidecar must exist, got {names:?}"
    );
    assert!(
        names.iter().all(|name| name.starts_with("ledger.cozo")),
        "g3: only the store, its sidecar and Cozo's own files may exist, got {names:?}"
    );
    drop(st);
}

#[test]
fn v3_open_takes_the_guard_too() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    CozoStorage::new(&path).expect("first open").shutdown();
    let (seen, _hook) = record_points();
    CozoStorage::new(&path).expect("g4: second open");
    assert!(
        seen.borrow().contains(&Point::GuardHeld),
        "g4: an open of a v3 store must take the guard, got {:?}",
        seen.borrow()
    );
}

#[test]
fn read_only_open_takes_no_guard_and_creates_no_sidecar() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    CozoStorage::new(&path).expect("create").shutdown();
    std::fs::remove_file(sidecar_of(&path)).expect("remove the sidecar (test only)");
    let (seen, _hook) = record_points();
    let reader = CozoStorage::new_read_only(&path).expect("g5: read-only open");
    drop(reader);
    assert!(
        !seen.borrow().iter().any(is_guard_point),
        "g5: a read-only open must take no guard, got {:?}",
        seen.borrow()
    );
    assert!(
        !sidecar_of(&path).exists(),
        "g5: a read-only open must not create the sidecar"
    );
}

#[test]
fn lock_identity_is_one_per_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("x")).expect("mkdir x");
    let canonical_dir = dunce::canonicalize(dir.path()).expect("canonical tempdir");
    for exists in [false, true] {
        if exists {
            std::fs::write(dir.path().join("ledger.cozo"), b"").expect("store file");
        }
        let id = |p: PathBuf| super::open_guard::lock_identity(&p).expect("identity");
        let base = id(dir.path().join("ledger.cozo"));
        assert_eq!(
            id(dir.path().join(".").join("ledger.cozo")),
            base,
            "g6a: `.` resolves (exists={exists})"
        );
        assert_eq!(
            id(dir.path().join("x").join("..").join("ledger.cozo")),
            base,
            "g6a: `x/..` resolves (exists={exists})"
        );
        assert_eq!(
            id(canonical_dir.join("ledger.cozo")),
            base,
            "g6a: raw and canonical temp dir spellings agree (exists={exists})"
        );
    }
}

#[test]
fn sidecar_path_is_a_sibling_open_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("ledger.cozo");
    let sidecar = super::open_guard::sidecar_path(&store);
    assert_eq!(sidecar.parent(), store.parent(), "g6b: a sibling");
    assert_eq!(
        sidecar.file_name().and_then(|n| n.to_str()),
        Some("ledger.cozo.open.lock"),
        "g6b: named <store>.open.lock"
    );
    assert_ne!(sidecar, store, "g6b: never the store itself");
}

#[test]
fn next_sleep_never_overshoots() {
    let ms = Duration::from_millis;
    let next = super::open_guard::next_sleep;
    assert_eq!(
        next(ms(10), ms(50)),
        ms(10),
        "g6c: capped by the remaining time"
    );
    assert_eq!(next(ms(1000), ms(50)), ms(50), "g6c: one poll interval");
    assert_eq!(
        next(Duration::ZERO, ms(50)),
        Duration::ZERO,
        "g6c: zero at the deadline"
    );
}

#[test]
fn acquire_release_acquire() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let short = Duration::from_millis(100);
    let first = super::open_guard::acquire(&path, Duration::from_millis(10), short)
        .expect("g6d: first acquire");
    drop(first);
    let second = super::open_guard::acquire(&path, Duration::from_millis(10), short)
        .expect("g6d: acquire after release");
    drop(second);
}

#[test]
fn contended_acquire_times_out_with_a_clear_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let poll = Duration::from_millis(10);
    let budget = Duration::from_millis(100);
    let holder = super::open_guard::acquire(&path, poll, budget).expect("holder");
    let text = err_text(super::open_guard::acquire(&path, poll, budget));
    assert!(text.is_some(), "g6e: a held guard must time out");
    let text = text.unwrap_or_default();
    for needle in [
        "ledger.cozo.open.lock",
        "polling",
        "local filesystem",
        "re-run",
    ] {
        assert!(
            text.contains(needle),
            "g6e: the timeout must mention {needle:?}, got: {text}"
        );
    }
    drop(holder);
    super::open_guard::acquire(&path, poll, budget).expect("g6e: acquire after the holder drops");
}

#[test]
fn same_process_second_handle_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(sidecar_of(&path))
            .expect("open sidecar")
    };
    let x = open();
    let y = open();
    assert!(
        fs4::fs_std::FileExt::try_lock_exclusive(&x).expect("lock x"),
        "g6f: the first handle takes the lock"
    );
    assert!(
        !fs4::fs_std::FileExt::try_lock_exclusive(&y).expect("try y"),
        "g6f: a second handle in the same process must be refused on this OS"
    );
    fs4::fs_std::FileExt::unlock(&x).expect("unlock x");
}

#[derive(Debug)]
enum GEv {
    Contended,
    Read(u32),
    Done(Result<(), String>),
}

#[test]
fn contended_opener_waits_for_the_holder_then_opens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let holder = super::open_guard::acquire(
        &path,
        super::open_guard::OPEN_GUARD_POLL,
        super::open_guard::OPEN_GUARD_BUDGET,
    )
    .expect("the test thread holds the guard");
    let (ev_tx, ev_rx) = mpsc::channel::<GEv>();
    let worker = {
        let path = path.clone();
        std::thread::spawn(move || {
            let hook_ev = ev_tx.clone();
            let _hook = migration_hooks::install(move |point| {
                match point {
                    Point::GuardContended => {
                        let _ = hook_ev.send(GEv::Contended);
                    }
                    Point::VersionRead(v) => {
                        let _ = hook_ev.send(GEv::Read(v));
                    }
                    _ => {}
                }
                Ok(())
            });
            let _ = ev_tx.send(GEv::Done(open_result(&path)));
        })
    };
    let first = ev_rx
        .recv_timeout(HANG)
        .unwrap_or_else(|err| panic!("hang guard at step 'B contends': {err}"));
    drop(holder);
    let mut events = vec![first];
    loop {
        let ev = ev_rx
            .recv_timeout(HANG)
            .unwrap_or_else(|err| panic!("hang guard at step 'B finishes': {err}"));
        let done = matches!(ev, GEv::Done(_));
        events.push(ev);
        if done {
            break;
        }
    }
    worker.join().expect("worker");
    let rendered = format!("{events:?}");
    assert!(
        matches!(events.first(), Some(GEv::Contended)),
        "g7: the opener must contend before it reads the version, got {rendered}"
    );
    let reads: Vec<u32> = events
        .iter()
        .filter_map(|ev| match ev {
            GEv::Read(v) => Some(*v),
            _ => None,
        })
        .collect();
    assert_eq!(
        reads,
        vec![2],
        "g7: the opener starts from the stored version 2"
    );
    assert!(
        matches!(events.last(), Some(GEv::Done(Ok(())))),
        "g7: the open must succeed, got {rendered}"
    );
    let reader = CozoStorage::new_read_only(&path).expect("read-only reopen");
    let got = dump(&reader);
    assert!(
        got == reference_dump(&v2_standard()) && got.version == "3",
        "g7: the opener must leave exactly the migrated rows\n got: {got:?}"
    );
    assert!(
        got == expected_v3(&v2_standard()),
        "g7: the migrated rows keep their provenance verbatim"
    );
}

#[test]
fn waiter_times_out_while_the_holder_migrates_and_the_store_is_unharmed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let (ev_tx, ev_rx) = mpsc::channel::<Ev>();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let _release = ReleaseOnDrop(vec![rel_tx.clone()]);
    let holder = {
        let path = path.clone();
        std::thread::spawn(move || {
            let hook_ev = ev_tx.clone();
            let _hook = migration_hooks::install(move |point| {
                if let Point::VersionRead(v) = point {
                    let _ = hook_ev.send(Ev::ARead(v));
                    let _ = rel_rx.recv_timeout(HANG);
                }
                Ok(())
            });
            let _ = ev_tx.send(Ev::ADone(open_result(&path)));
        })
    };
    match wait_for(&ev_rx, "A holds the guard mid-open") {
        Ev::ARead(2) => {}
        other => panic!("g8: unexpected event {other:?}"),
    }
    let text = err_text(super::open_guard::acquire(
        &path,
        Duration::from_millis(10),
        Duration::from_millis(100),
    ));
    rel_tx.send(()).expect("release A");
    let a_result = match wait_for(&ev_rx, "A finishes") {
        Ev::ADone(result) => result,
        other => panic!("g8: unexpected event {other:?}"),
    };
    holder.join().expect("holder thread");
    assert!(text.is_some(), "g8: the waiter must time out");
    let text = text.unwrap_or_default();
    for needle in [
        "ledger.cozo.open.lock",
        "polling",
        "local filesystem",
        "re-run",
    ] {
        assert!(
            text.contains(needle),
            "g8: the timeout must mention {needle:?}, got: {text}"
        );
    }
    assert!(a_result.is_ok(), "g8: the holder must finish: {a_result:?}");
    let reader = CozoStorage::new_read_only(&path).expect("read-only reopen");
    let got = dump(&reader);
    assert!(
        got == reference_dump(&v2_standard()) && got.version == "3",
        "g8: the waiter must change nothing and the holder must finish\n got: {got:?}"
    );
}

#[test]
fn read_only_open_of_a_missing_path_is_characterized() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let (seen, _hook) = record_points();
    let outcome = match CozoStorage::new_read_only(&path) {
        Ok(reader) => {
            drop(reader);
            "ok"
        }
        Err(_) => "err",
    };
    println!("g9: outcome={outcome} store_file_exists={}", path.exists());
    assert!(
        !seen.borrow().iter().any(is_guard_point),
        "g9: a read-only open must take no guard, got {:?}",
        seen.borrow()
    );
    assert!(
        !sidecar_of(&path).exists(),
        "g9: a read-only open must not create the sidecar"
    );
}

// ---- C5: the atomic rewrite (green-after-only) ------------------------------------

fn migrate_paged(fx: &V2Fixture, page_rows: usize) -> Dump {
    let st = store_with(fx);
    super::init::migrate_v2_to_v3(&st, page_rows).expect("paged migration");
    dump(&st)
}

fn assert_paged_equals_expected(label: &str, fx: &V2Fixture, pages: &[usize]) {
    let want = expected_v3(fx);
    for &page_rows in pages {
        let got = migrate_paged(fx, page_rows);
        assert!(
            got == want,
            "{label}: page size {page_rows} must give the expected v3 rows\n got: {got:?}\nwant: {want:?}"
        );
    }
}

#[test]
fn v2_to_v3_multi_page_visits_each_row_once() {
    let ids = [
        ("a::f", "symbol"),
        ("a::g", "code"),
        ("src/a.rs", "file"),
        ("src/b.rs", "file"),
        ("urn-legacy/x.rs", "file"),
        ("urn:other/y.rs", "file"),
        ("util/y.rs", "file"),
        ("zeta/z.rs", "file"),
        ("zz/last.rs", "file"),
    ];
    let fx = V2Fixture {
        nodes: ids
            .iter()
            .map(|(id, category)| n(id, id, category, 0.5, json!({"k": 1})))
            .collect(),
        edges: vec![
            e("src/a.rs", "src/b.rs", "imports", 0.9, "p1"),
            e("a::f", "a::g", "calls", 1.0, "p2"),
            e("urn-legacy/x.rs", "util/y.rs", "imports", 0.5, "p3"),
            e("zeta/z.rs", "urn:other/y.rs", "imports", 0.5, "p4"),
            e("zz/last.rs", "src/a.rs", "imports", 0.5, "p5"),
            e("util/y.rs", "zz/last.rs", "imports", 0.5, "p6"),
        ],
    };
    assert_paged_equals_expected("multi-page", &fx, &[2]);
}

#[test]
fn v2_to_v3_edge_source_spanning_pages() {
    let mut edges: Vec<EdgeIn> = (1..=5)
        .map(|i| e("s.rs", &format!("t{i}.rs"), "imports", 0.5, "p"))
        .collect();
    edges.push(e("u.rs", "t1.rs", "imports", 0.5, "p"));
    let fx = V2Fixture {
        nodes: vec![
            n("s.rs", "s", "file", 0.0, json!({})),
            n("u.rs", "u", "file", 0.0, json!({})),
        ],
        edges,
    };
    assert_paged_equals_expected("esp", &fx, &[1, 2, 3]);
}

#[test]
fn v2_to_v3_collision_winner_is_page_size_independent() {
    for winner_on_slash in [true, false] {
        let fx = collide_fixture_ordered(10, winner_on_slash);
        let want = expected_v3(&fx);
        let dumps: Vec<Dump> = [1, 2, 3, 1000]
            .iter()
            .map(|&page_rows| migrate_paged(&fx, page_rows))
            .collect();
        for (got, page_rows) in dumps.iter().zip([1, 2, 3, 1000]) {
            assert!(
                *got == want,
                "cps: page size {page_rows} (winner_on_slash={winner_on_slash}) must keep the oracle's winner\n got: {got:?}\nwant: {want:?}"
            );
            assert_eq!(
                (got.nodes.len(), got.edges.len()),
                (11, 11),
                "cps: one row per colliding key"
            );
        }
    }
}

#[test]
fn v2_to_v3_ids_either_side_of_the_prefix_interval_migrate_once() {
    let mut fx = v2_standard();
    let odd = [
        "urn:ledgerful9x",
        "urn:ledgerful;",
        "urn:ledgerful;x",
        "urn:ledgerfulz",
    ];
    for id in odd {
        fx.nodes.push(n(id, id, "file", 0.1, json!({})));
    }
    fx.edges.push(e(odd[0], odd[1], "imports", 0.5, "b1"));
    fx.edges.push(e(odd[2], odd[3], "imports", 0.5, "b2"));
    fx.edges.push(e(odd[3], odd[0], "imports", 0.5, "b3"));
    assert_paged_equals_expected("bnd", &fx, &[1, 2, 3]);
}

/// Pairs that normalize to one URN and tie on everything but the float.
fn non_finite_fixture() -> V2Fixture {
    let mut nodes = vec![
        n("src/a.rs", "x", "file", f64::NAN, json!({})),
        n("src\\a.rs", "x", "file", f64::INFINITY, json!({})),
        n("src/b.rs", "x", "file", f64::NEG_INFINITY, json!({})),
        n("src\\b.rs", "x", "file", 0.0, json!({})),
        n("src/c.rs", "x", "file", f64::INFINITY, json!({})),
        n("src\\c.rs", "x", "file", 1.0, json!({})),
    ];
    let mut edges = vec![
        e("a/s.rs", "t.rs", "imports", f64::NAN, "p"),
        e("a\\s.rs", "t.rs", "imports", f64::INFINITY, "p"),
        e("b/s.rs", "t.rs", "imports", f64::NEG_INFINITY, "p"),
        e("b\\s.rs", "t.rs", "imports", 0.0, "p"),
        e("c/s.rs", "t.rs", "imports", f64::INFINITY, "p"),
        e("c\\s.rs", "t.rs", "imports", 1.0, "p"),
    ];
    for i in 0..5 {
        nodes.push(n(&format!("src/f{i}.rs"), "f", "file", 0.0, json!({})));
        edges.push(e(&format!("b/f{i}.rs"), "t.rs", "imports", 0.5, "p"));
    }
    V2Fixture { nodes, edges }
}

#[test]
fn v2_to_v3_non_finite_collision_is_page_size_independent() {
    let fx = non_finite_fixture();
    let want = format!("{:?}", expected_v3(&fx));
    for page_rows in [1, 2, 3, 1000] {
        let got = migrate_paged(&fx, page_rows);
        let rendered = format!("{got:?}");
        assert_eq!(
            rendered, want,
            "nfc: page size {page_rows} must keep the total_cmp winner"
        );
        let risk = |id: &str| {
            got.nodes
                .iter()
                .find(|r| r.0 == urn_file(id))
                .map(|r| r.3)
                .unwrap_or(0.0)
        };
        assert!(risk("src/a.rs").is_nan(), "nfc: NaN wins over +inf");
        assert_eq!(risk("src/b.rs"), 0.0, "nfc: 0.0 wins over -inf");
        assert!(
            risk("src/c.rs").is_infinite() && risk("src/c.rs") > 0.0,
            "nfc: +inf wins over 1.0"
        );
    }
}

#[test]
fn v2_to_v3_fault_before_commit_leaves_v2_store_unchanged() {
    fault_at(Point::BeforeCommit, "a1c");
}

#[test]
fn v2_to_v3_in_tx_version_check_makes_the_rewrite_a_noop() {
    let st = store_with(&v2_standard());
    set_version(&st, "3");
    let before = dump(&st);
    let (seen, _hook) = record_points();
    super::init::migrate_v2_to_v3(&st, 2).expect("in-tx version check");
    assert!(
        seen.borrow().contains(&Point::TxVersionRead(3)),
        "the in-transaction read must see version 3, got {:?}",
        seen.borrow()
    );
    assert!(dump(&st) == before, "a v3 store must be left unchanged");
}

#[test]
fn second_call_is_a_noop_and_writes_nothing() {
    let st = store_with(&v2_standard());
    st.migrate_cozo_schema().expect("first migration");
    let before = dump(&st);
    let (seen, _hook) = record_points();
    st.migrate_cozo_schema().expect("second call");
    let seen = seen.borrow().clone();
    assert!(
        seen.contains(&Point::VersionRead(3)),
        "the second call reads version 3, got {seen:?}"
    );
    assert!(
        !seen.iter().any(|p| matches!(p, Point::TxVersionRead(_))),
        "the second call opens no transaction, got {seen:?}"
    );
    assert!(dump(&st) == before, "the second call writes nothing");
}

#[test]
fn commit_outcome_surfaces_the_inner_error() {
    use super::init::commit_outcome;
    type Reply = std::result::Result<NamedRows, String>;
    let inner = err_text(commit_outcome(Ok::<Reply, String>(Err("disk full".into()))))
        .expect("an inner commit error is an error");
    assert!(
        inner.contains("commit failed") && inner.contains("disk full"),
        "the inner layer must be surfaced, got: {inner}"
    );
    assert!(
        commit_outcome(Ok::<Reply, String>(Ok(NamedRows::default()))).is_ok(),
        "a successful commit is Ok"
    );
    assert!(
        commit_outcome(Err::<Reply, String>("disconnected".into())).is_err(),
        "a closed channel is an error"
    );
}

#[test]
fn migration_tx_waits_for_worker_completion() {
    let st = store_with(&v2_standard());
    let tx = super::init::MigrationTx::begin(&st).expect("begin");
    let finished = tx.completion_probe();
    tx.commit().expect("commit of an empty transaction");
    assert!(
        finished(),
        "after commit returns the worker must have finished"
    );
    let tx = super::init::MigrationTx::begin(&st).expect("begin");
    let finished = tx.completion_probe();
    drop(tx);
    assert!(finished(), "after drop the worker must have finished");
}

#[derive(Debug)]
enum CEv {
    AtCommit,
    Done(Result<(), String>),
}

/// Runs `CozoStorage::new(path)` on a worker whose `BeforeCommit` hook reports
/// and then waits for the release channel.
fn open_paused_at_commit(
    path: &Path,
    ev: mpsc::Sender<CEv>,
    release: mpsc::Receiver<()>,
) -> std::thread::JoinHandle<()> {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let hook_ev = ev.clone();
        let _hook = migration_hooks::install(move |point| {
            if point == Point::BeforeCommit {
                let _ = hook_ev.send(CEv::AtCommit);
                let _ = release.recv_timeout(HANG);
            }
            Ok(())
        });
        let _ = ev.send(CEv::Done(open_result(&path)));
    })
}

fn wait_c(rx: &mpsc::Receiver<CEv>, step: &str) -> CEv {
    rx.recv_timeout(HANG)
        .unwrap_or_else(|err| panic!("hang guard at step '{step}': {err}"))
}

fn node_ids(st: &CozoStorage) -> Vec<String> {
    first_col(&st.run_script("?[id] := *node{id}").expect("node ids"))
}

fn edge_endpoints(st: &CozoStorage) -> Vec<String> {
    let rows = st
        .run_script("?[source, target] := *edge{source, target}")
        .expect("edge endpoints");
    rows.rows
        .iter()
        .flat_map(|r| [cell_str(&r[0]), cell_str(&r[1])])
        .collect()
}

fn prefixed(id: &str) -> bool {
    id.starts_with("urn:ledgerful:")
}

#[test]
fn read_only_open_during_migration_sees_only_committed_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let observed: std::rc::Rc<std::cell::RefCell<Option<Result<Dump, String>>>> =
        Default::default();
    let sink = observed.clone();
    let reader_path = path.clone();
    let _hook = migration_hooks::install(move |point| {
        if point == Point::AfterNodes {
            let seen = CozoStorage::new_read_only(&reader_path)
                .map(|reader| dump(&reader))
                .map_err(|err| report_text(&err));
            *sink.borrow_mut() = Some(seen);
        }
        Ok(())
    });
    CozoStorage::new(&path).expect("r6: migration");
    let observed = observed.borrow_mut().take().expect("r6: the hook ran");
    match &observed {
        Ok(seen) => {
            println!("r6: branch=opened version={}", seen.version);
            assert!(
                seen.nodes.iter().all(|r| !prefixed(&r.0)) && seen.version == "2",
                "r6: a reader mid-migration must see only committed v2 state, got {seen:?}"
            );
        }
        Err(text) => {
            println!("r6: branch=lock-error text={text}");
            assert!(
                text.to_lowercase().contains("lock"),
                "r6: a refused reader must fail on a lock, got: {text}"
            );
        }
    }
    let reader = CozoStorage::new_read_only(&path).expect("reopen");
    assert!(
        dump(&reader) == expected_v3(&v2_standard()),
        "r6: after the migration the store holds the expected v3 rows"
    );
}

#[test]
fn read_only_queries_straddling_commit_are_each_pure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let reader = CozoStorage::new_read_only(&path).expect("reader before the migration");
    let (ev_tx, ev_rx) = mpsc::channel::<CEv>();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let _release = ReleaseOnDrop(vec![rel_tx.clone()]);
    let worker = open_paused_at_commit(&path, ev_tx, rel_rx);
    assert!(
        matches!(wait_c(&ev_rx, "M reaches BeforeCommit"), CEv::AtCommit),
        "r7: the writer must reach BeforeCommit"
    );
    let q1 = node_ids(&reader);
    rel_tx.send(()).expect("release M");
    let done = wait_c(&ev_rx, "M finishes");
    worker.join().expect("worker");
    assert!(
        matches!(done, CEv::Done(Ok(()))),
        "r7: the migration must succeed, got {done:?}"
    );
    let q2 = node_ids(&reader);
    let q3 = edge_endpoints(&reader);
    let class = |ids: &[String]| {
        (
            ids.iter().filter(|id| !prefixed(id)).count(),
            ids.iter().filter(|id| prefixed(id)).count(),
        )
    };
    println!(
        "r7: q1 (plain, prefixed)={:?} q2={:?} q3={:?}",
        class(&q1),
        class(&q2),
        class(&q3)
    );
    assert_eq!(class(&q1), (4, 0), "r7: Q1 before the commit is pure v2");
    assert_eq!(class(&q2), (0, 4), "r7: Q2 after the commit is pure v3");
    assert!(
        !q3.is_empty() && q3.iter().all(|id| prefixed(id)),
        "r7: Q3 after the commit is pure v3, got {q3:?}"
    );
}

#[test]
fn commit_refused_by_an_open_read_transaction_leaves_v2_and_retry_succeeds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let before = dump(&CozoStorage::new_read_only(&path).expect("pre-run reader"));
    let (ev_tx, ev_rx) = mpsc::channel::<CEv>();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let _release = ReleaseOnDrop(vec![rel_tx.clone()]);
    let worker = open_paused_at_commit(&path, ev_tx, rel_rx);
    assert!(
        matches!(wait_c(&ev_rx, "W reaches BeforeCommit"), CEv::AtCommit),
        "r8: the writer must reach BeforeCommit"
    );
    let reader =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("r8: reader connection");
    let established = reader
        .execute_batch("BEGIN")
        .and_then(|()| reader.query_row("SELECT count(*) FROM cozo", [], |r| r.get::<_, i64>(0)));
    assert!(
        established.is_ok(),
        "r8: the read transaction must be established: {established:?}"
    );
    rel_tx.send(()).expect("release W");
    let done = wait_c(&ev_rx, "W finishes");
    worker.join().expect("worker");
    let text = match done {
        CEv::Done(Err(text)) => text,
        other => panic!("r8: the commit must fail while a read transaction is open, got {other:?}"),
    };
    println!("r8: commit error: {text}");
    assert!(
        text.contains("commit failed"),
        "r8: the failure must come from the commit, got: {text}"
    );
    reader.execute_batch("ROLLBACK").expect("reader rollback");
    drop(reader);
    let after = dump(&CozoStorage::new_read_only(&path).expect("reopen"));
    assert!(
        after == before && after.version == "2",
        "r8: a refused commit must leave the v2 store intact\n got: {after:?}"
    );
    let st = CozoStorage::new(&path).expect("r8: the retry must succeed");
    assert!(
        dump(&st) == expected_v3(&v2_standard()),
        "r8: the retry must leave the expected v3 rows"
    );
}

#[test]
fn urn_scheme_prefix_matches_build_urn() {
    use super::init::{URN_SCHEME_END, URN_SCHEME_PREFIX};
    for kind in [NodeKind::File, NodeKind::Symbol] {
        assert!(
            build_urn(kind, "x").starts_with(URN_SCHEME_PREFIX),
            "build_urn output starts with the prefix"
        );
    }
    let mut end = URN_SCHEME_PREFIX.as_bytes().to_vec();
    if let Some(last) = end.last_mut() {
        *last += 1;
    }
    assert_eq!(
        end.as_slice(),
        URN_SCHEME_END.as_bytes(),
        "the end is the prefix with its last byte incremented"
    );
    let in_interval = |s: &str| (URN_SCHEME_PREFIX..URN_SCHEME_END).contains(&s);
    let inside = [
        "urn:ledgerful:".to_string(),
        "urn:ledgerful:file:x".to_string(),
        "urn:ledgerful:\u{10FFFF}".to_string(),
        BOUNDARY.to_string(),
    ];
    for s in &inside {
        assert!(
            s.starts_with(URN_SCHEME_PREFIX) && in_interval(s),
            "{s:?} is inside"
        );
    }
    for s in ["urn:ledgerful9", "urn:ledgerful;", "urn:ledgerful;x"] {
        assert!(
            !s.starts_with(URN_SCHEME_PREFIX) && !in_interval(s),
            "{s:?} is outside"
        );
    }
}

#[test]
fn fresh_on_disk_store_reaches_v3_without_refusal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let st = CozoStorage::new(&dir.path().join("ledger.cozo")).expect("fresh store");
    assert_eq!(dump_version(&st), "3", "a fresh store is at version 3");
}

#[test]
fn refusal_text_names_the_recovery_procedure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _) = on_disk_store(
        dir.path(),
        Shape::MissingRelations { with_edge: true },
        Offender::LegacyNode,
    );
    let text = err_text(CozoStorage::new(&path)).expect("txt: the open is refused");
    for needle in [
        "refusing to migrate",
        "ledger.cozo-journal",
        "cozo-snapshot",
        "never delete",
        "index --analyze-graph",
        "ledger commit",
        "index --semantic",
        "urn:ledgerful:legacy.rs",
    ] {
        assert!(
            text.contains(needle),
            "txt: the refusal must mention {needle:?}, got: {text}"
        );
    }
}

#[test]
fn single_pass_result_equals_expected_v3() {
    assert!(
        reference_dump(&v2_standard()) == expected_v3(&v2_standard()),
        "the single-pass result has verbatim provenance"
    );
}

// ---- PRB: the pinned multi-transaction protocol ----------------------------------

fn first_col(rows: &NamedRows) -> Vec<String> {
    let mut out: Vec<String> = rows.rows.iter().map(|r| cell_str(&r[0])).collect();
    out.sort();
    out
}

fn strings(items: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = items.iter().map(|v| v.to_string()).collect();
    out.sort();
    out
}

fn plain_node(id: &str) -> NodeIn {
    n(id, id, "file", 0.0, json!({}))
}

const LOW: &str = "?[id, label, category, risk_score, metadata] := *node{id, label, category, risk_score, metadata}, id < \"urn:ledgerful:\"\n:limit 3";
const HIGH: &str = "?[id, label, category, risk_score, metadata] := *node{id, label, category, risk_score, metadata}, id >= \"urn:ledgerful;\"\n:limit 3";
const PROBE_NODE: &str =
    "?[id] := *node{id}, id >= \"urn:ledgerful:\", id < \"urn:ledgerful;\"\n:limit 1";
const PROBE_SOURCE: &str = "?[source] := *edge{source}, source >= \"urn:ledgerful:\", source < \"urn:ledgerful;\"\n:limit 1";
const PROBE_TARGET: &str = "?[target] := *edge{target}, target >= \"urn:ledgerful:\", target < \"urn:ledgerful;\"\n:limit 1";
const EDGE_LOW: &str = "?[source, target, relation, confidence, provenance_id] := *edge{source, target, relation, confidence, provenance_id}, source < \"urn:ledgerful:\"\n:limit 3";
const EDGE_HIGH: &str = "?[source, target, relation, confidence, provenance_id] := *edge{source, target, relation, confidence, provenance_id}, source >= \"urn:ledgerful;\"\n:limit 3";

/// Drop the sender and wait until the worker has dropped its result sender,
/// which it does only after the transaction itself was dropped.
fn settle(tx: cozo::MultiTransaction) {
    let cozo::MultiTransaction { sender, receiver } = tx;
    drop(sender);
    while receiver.recv_timeout(HANG).is_ok() {}
}

fn prb_engine(engine: &str, path: &Path) {
    let db = DbInstance::new(engine, path, "").expect("prb: open");
    for script in [CREATE_NODE_TABLE, CREATE_EDGE_TABLE, OLDER_FTS_INDEX] {
        db.run_script(script, BTreeMap::new(), ScriptMutability::Mutable)
            .expect("prb: schema");
    }
    let read_ids = |db: &DbInstance| {
        first_col(
            &db.run_script(
                "?[id] := *node{id}",
                BTreeMap::new(),
                ScriptMutability::Immutable,
            )
            .expect("prb: read"),
        )
    };

    // (a) read-your-writes inside a write transaction.
    let tx = db.multi_transaction(true);
    tx.run_script(PUT_NODES, batch(vec![node_cells(&plain_node("a"))]))
        .expect("prb(a): put");
    let seen = first_col(
        &tx.run_script("?[id] := *node{id}", BTreeMap::new())
            .expect("prb(a): read"),
    );
    assert_eq!(seen, strings(&["a"]), "prb(a) {engine}: read-your-writes");
    // (b) a failed query leaves the transaction usable.
    assert!(
        tx.run_script("?[k] := *no_such_relation{k}", BTreeMap::new())
            .is_err(),
        "prb(b) {engine}: the bad query must fail"
    );
    let seen = first_col(
        &tx.run_script("?[id] := *node{id}", BTreeMap::new())
            .expect("prb(b): read after error"),
    );
    assert_eq!(seen, strings(&["a"]), "prb(b) {engine}: still usable");
    // (c) commit through the channel returns the inner Ok.
    tx.sender
        .send(TransactionPayload::Commit)
        .expect("prb(c): send commit");
    let reply = tx.receiver.recv().expect("prb(c): reply");
    assert!(reply.is_ok(), "prb(c) {engine}: commit reply must be Ok");
    settle(tx);
    assert_eq!(read_ids(&db), strings(&["a"]), "prb(c) {engine}: committed");

    // (d) a dropped transaction rolls back.
    let tx = db.multi_transaction(true);
    tx.run_script(PUT_NODES, batch(vec![node_cells(&plain_node("d"))]))
        .expect("prb(d): put");
    settle(tx);
    assert_eq!(
        read_ids(&db),
        strings(&["a"]),
        "prb(d) {engine}: drop rolls back"
    );
    // (e) abort rolls back.
    let tx = db.multi_transaction(true);
    tx.run_script(PUT_NODES, batch(vec![node_cells(&plain_node("e"))]))
        .expect("prb(e): put");
    tx.abort().expect("prb(e): abort");
    settle(tx);
    assert_eq!(
        read_ids(&db),
        strings(&["a"]),
        "prb(e) {engine}: abort rolls back"
    );

    // (f1) the script forms on an ordinary set.
    let tx = db.multi_transaction(true);
    let ordinary = [
        "a",
        "urn-legacy/x",
        "urn:ledgerful:file:x",
        "urn:other:y",
        "util/z",
    ];
    let nodes: Vec<NodeIn> = ordinary.iter().copied().map(plain_node).collect();
    tx.run_script(PUT_NODES, batch(nodes.iter().map(node_cells).collect()))
        .expect("prb(f1): put nodes");
    let edges: Vec<EdgeIn> = ordinary
        .iter()
        .map(|id| e(id, "t", "imports", 1.0, "p"))
        .collect();
    tx.run_script(PUT_EDGES, batch(edges.iter().map(edge_cells).collect()))
        .expect("prb(f1): put edges");
    let q = |script: &str| {
        first_col(
            &tx.run_script(script, BTreeMap::new())
                .unwrap_or_else(|err| panic!("prb(f1): {script}: {err:?}")),
        )
    };
    assert_eq!(
        q(LOW),
        strings(&["a", "urn-legacy/x"]),
        "prb(f1) {engine}: low range"
    );
    assert_eq!(
        q(HIGH),
        strings(&["urn:other:y", "util/z"]),
        "prb(f1) {engine}: high range"
    );
    assert_eq!(
        q(PROBE_NODE),
        strings(&["urn:ledgerful:file:x"]),
        "prb(f1) {engine}: node probe"
    );
    assert_eq!(
        q(PROBE_SOURCE),
        strings(&["urn:ledgerful:file:x"]),
        "prb(f1) {engine}: source probe"
    );
    assert_eq!(
        q(EDGE_LOW),
        strings(&["a", "urn-legacy/x"]),
        "prb(f1) {engine}: edge low range"
    );
    assert_eq!(
        q(EDGE_HIGH),
        strings(&["urn:other:y", "util/z"]),
        "prb(f1) {engine}: edge high range"
    );
    let mut ids = BTreeMap::new();
    ids.insert(
        "ids".to_string(),
        DataValue::List(Box::new(vec![
            DataValue::List(Box::new(vec![s("a")])),
            DataValue::List(Box::new(vec![s("nope")])),
        ])),
    );
    let joined = tx
        .run_script(
            "ids[id] <- $ids\n?[id, label, category, risk_score, metadata] := ids[id], *node{id, label, category, risk_score, metadata}",
            ids,
        )
        .expect("prb(f1): join lookup");
    assert_eq!(
        first_col(&joined),
        strings(&["a"]),
        "prb(f1) {engine}: join lookup"
    );
    tx.run_script(
        "?[id] <- $batch :rm node {id}",
        batch(vec![DataValue::List(Box::new(vec![s("a")]))]),
    )
    .expect("prb(f1): rm node");
    tx.run_script(
        "old_edges[source, target, relation] <- $batch\n?[source, target, relation] := old_edges[source, target, relation], *edge{source, target, relation}\n:rm edge {source, target, relation}",
        batch(vec![DataValue::List(Box::new(vec![s("a"), s("t"), s("imports")]))]),
    )
    .expect("prb(f1): rm edge");
    assert!(
        !q("?[id] := *node{id}").contains(&"a".to_string()),
        "prb(f1) {engine}: rm node removed the row"
    );
    assert!(
        !q("?[source] := *edge{source}").contains(&"a".to_string()),
        "prb(f1) {engine}: rm edge removed the row"
    );
    tx.abort().expect("prb(f1): abort");
    settle(tx);

    // (f2) round-4 finding 3: the boundary id is the only row in the interval.
    let tx = db.multi_transaction(true);
    let boundary_set = ["a", "urn:ledgerful9x", "urn:ledgerful;x", BOUNDARY];
    let nodes: Vec<NodeIn> = boundary_set.iter().copied().map(plain_node).collect();
    tx.run_script(PUT_NODES, batch(nodes.iter().map(node_cells).collect()))
        .expect("prb(f2): put nodes");
    let mut edges: Vec<EdgeIn> = boundary_set
        .iter()
        .map(|id| e(id, "t", "imports", 1.0, "p"))
        .collect();
    edges.extend(
        boundary_set
            .iter()
            .map(|id| e("s", id, "imports", 1.0, "p")),
    );
    tx.run_script(PUT_EDGES, batch(edges.iter().map(edge_cells).collect()))
        .expect("prb(f2): put edges");
    let q = |script: &str| {
        first_col(
            &tx.run_script(script, BTreeMap::new())
                .unwrap_or_else(|err| panic!("prb(f2): {script}: {err:?}")),
        )
    };
    assert_eq!(
        q(PROBE_NODE),
        strings(&[BOUNDARY]),
        "prb(f2) {engine}: node probe"
    );
    assert_eq!(
        q(PROBE_SOURCE),
        strings(&[BOUNDARY]),
        "prb(f2) {engine}: source probe"
    );
    assert_eq!(
        q(PROBE_TARGET),
        strings(&[BOUNDARY]),
        "prb(f2) {engine}: target probe"
    );
    assert_eq!(
        q(LOW),
        strings(&["a", "urn:ledgerful9x"]),
        "prb(f2) {engine}: low range"
    );
    assert_eq!(
        q(HIGH),
        strings(&["urn:ledgerful;x"]),
        "prb(f2) {engine}: high range"
    );
    tx.abort().expect("prb(f2): abort");
    settle(tx);

    // (g) typed batches round-trip non-finite floats; a JSON batch cannot.
    let tx = db.multi_transaction(true);
    let odd = [
        ("nan", f64::NAN),
        ("pinf", f64::INFINITY),
        ("ninf", f64::NEG_INFINITY),
    ];
    let nodes: Vec<NodeIn> = odd
        .iter()
        .map(|(id, v)| n(id, id, "file", *v, json!({})))
        .collect();
    tx.run_script(PUT_NODES, batch(nodes.iter().map(node_cells).collect()))
        .expect("prb(g): typed nodes");
    let edges: Vec<EdgeIn> = odd
        .iter()
        .map(|(id, v)| e(id, "t", "imports", *v, "p"))
        .collect();
    tx.run_script(PUT_EDGES, batch(edges.iter().map(edge_cells).collect()))
        .expect("prb(g): typed edges");
    let back = node_rows(
        &tx.run_script(READ_NODES, BTreeMap::new())
            .expect("prb(g): read"),
    );
    let risk = |id: &str| back.iter().find(|r| r.0 == id).map(|r| r.3).unwrap_or(0.0);
    assert!(risk("nan").is_nan(), "prb(g) {engine}: NaN round-trips");
    assert!(
        risk("pinf").is_infinite() && risk("pinf") > 0.0,
        "prb(g) {engine}: +inf round-trips"
    );
    assert!(
        risk("ninf").is_infinite() && risk("ninf") < 0.0,
        "prb(g) {engine}: -inf round-trips"
    );
    let back = edge_rows(
        &tx.run_script(READ_EDGES, BTreeMap::new())
            .expect("prb(g): read edges"),
    );
    assert!(
        back.iter().any(|r| r.0 == "nan" && r.3.is_nan()),
        "prb(g) {engine}: NaN confidence round-trips"
    );
    let mut json_batch = BTreeMap::new();
    json_batch.insert(
        "batch".to_string(),
        DataValue::from(json!([["j", "j", "file", f64::NAN, {}]])),
    );
    assert!(
        tx.run_script(PUT_NODES, json_batch).is_err(),
        "prb(g) {engine}: a JSON batch turns NaN into null, which a Float column rejects"
    );
    tx.abort().expect("prb(g): abort");
    settle(tx);
}

#[test]
fn cozo_multi_transaction_protocol_probe() {
    prb_engine("mem", Path::new(""));
    let dir = tempfile::tempdir().expect("tempdir");
    prb_engine("sqlite", &dir.path().join("prb.cozo"));
}

// ---- measurement (slow tier only) ------------------------------------------------

fn current_rss(system: &mut sysinfo::System, pid: sysinfo::Pid) -> u64 {
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_memory(),
    );
    system.process(pid).map(|p| p.memory()).unwrap_or(0)
}

fn probe_id(i: usize) -> (String, &'static str) {
    let k = i % 50;
    let first_half = i % 4 < 2;
    match (first_half, i.is_multiple_of(2)) {
        (true, true) => (format!("src/d{k}/f{i}.rs"), "file"),
        (true, false) => (format!("d{k}::f{i}"), "symbol"),
        (false, true) => (format!("util/d{k}/f{i}.rs"), "file"),
        (false, false) => (format!("web/d{k}/f{i}.rs"), "file"),
    }
}

#[test]
#[allow(non_snake_case)]
fn v2_to_v3_scale_probe__slow() {
    let nodes_n: usize = std::env::var("LEDGERFUL_0628_PROBE_NODES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(PROBE_DEFAULT_NODES);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let ids: Vec<(String, &'static str)> = (0..nodes_n).map(probe_id).collect();
    let mut nodes: Vec<NodeIn> = ids
        .iter()
        .map(|(id, category)| n(id, "n", category, 0.5, json!({"k": 1})))
        .collect();
    let mut edges: Vec<EdgeIn> = Vec::with_capacity(nodes_n * 3 + 4500);
    for (i, (source, _)) in ids.iter().enumerate() {
        for offset in [1, 7, 13] {
            let target = &ids[(i + offset) % nodes_n].0;
            edges.push(e(source, target, "imports", 0.5, "prov"));
        }
    }
    for hub in 0..3 {
        let source = format!("hub/h{hub}.rs");
        nodes.push(n(&source, "hub", "file", 0.5, json!({})));
        for k in 0..1500 {
            let target = &ids[(hub * 1500 + k) % nodes_n].0;
            edges.push(e(&source, target, "imports", 0.5, "prov"));
        }
    }
    let (node_total, edge_total) = (nodes.len(), edges.len());
    {
        let fx = V2Fixture { nodes, edges };
        let st = CozoStorage::new(&path).expect("fresh store");
        seed_v2(&st, &fx);
        st.shutdown();
    }

    let pid = sysinfo::Pid::from_u32(std::process::id());
    let mut system = sysinfo::System::new();
    let rss_before = current_rss(&mut system, pid);
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let sampler = std::thread::spawn(move || {
        let mut system = sysinfo::System::new();
        let mut peak = 0u64;
        loop {
            peak = peak.max(current_rss(&mut system, pid));
            match stop_rx.recv_timeout(Duration::from_millis(25)) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                _ => break peak,
            }
        }
    });
    let started = std::time::Instant::now();
    let st = CozoStorage::new(&path).expect("migration");
    let wall_ms = started.elapsed().as_millis();
    let _ = stop_tx.send(());
    let peak = sampler.join().expect("sampler").max(rss_before);
    let mb = |b: u64| b / (1024 * 1024);
    let line = format!(
        "scale-probe nodes={nodes_n} edges={edge_total} wall_ms={wall_ms} rss_before_mb={} rss_peak_mb={} growth_mb={} profile={}",
        mb(rss_before),
        mb(peak),
        mb(peak.saturating_sub(rss_before)),
        if cfg!(debug_assertions) {
            "dev"
        } else {
            "release"
        }
    );
    eprintln!("{line}");
    println!("{line}");
    if let Ok(out) = std::env::var("LEDGERFUL_0628_PROBE_OUT") {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(out)
            .expect("probe output file");
        writeln!(file, "{line}").expect("write probe line");
    }
    let count = |script: &str| {
        st.run_script(script)
            .expect("count")
            .rows
            .first()
            .and_then(|r| r.first())
            .and_then(DataValue::get_int)
            .unwrap_or(-1)
    };
    assert_eq!(
        count("?[count(id)] := *node{id}"),
        node_total as i64,
        "probe: node count unchanged"
    );
    assert_eq!(
        count("?[count(source)] := *edge{source, target, relation}"),
        edge_total as i64,
        "probe: edge count unchanged"
    );
    assert_eq!(dump_version(&st), "3", "probe: version is 3");
}

fn dump_version(st: &CozoStorage) -> String {
    st.run_script("?[value] := *cozo_meta{key: \"cozo_schema_version\", value: value}")
        .expect("version")
        .rows
        .first()
        .and_then(|r| r.first())
        .map(cell_str)
        .unwrap_or_default()
}

// ---- round 7: one resolved store path, and a joined worker ------------------------

/// A file symlink on both OSes. A privilege error fails the test: it must not
/// skip silently.
fn file_symlink(target: &Path, link: &Path) {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(target, link);
    if let Err(err) = made {
        panic!(
            "creating the file symlink {} -> {} failed ({err}); this test needs file symlinks and fails instead of skipping",
            link.display(),
            target.display()
        );
    }
}

fn backend_paths(seen: &Seen) -> Vec<PathBuf> {
    seen.borrow()
        .iter()
        .filter_map(|point| match point {
            Point::BackendOpen(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn alias_open_through_a_file_symlink_uses_the_target_path_and_sidecar() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("ledger.cozo");
    drop(CozoStorage::new(&target).expect("al1: create the store"));
    let link = dir.path().join("alias.cozo");
    file_symlink(&target, &link);
    let canonical = dunce::canonicalize(&target).expect("al1: canonical target");
    let (seen, hook) = record_points();
    drop(CozoStorage::new(&link).expect("al1: writable open through the link"));
    drop(CozoStorage::new(&target).expect("al1: writable open through the target"));
    drop(CozoStorage::new_read_only(&link).expect("al1: read-only open through the link"));
    drop(hook);
    let paths = backend_paths(&seen);
    assert_eq!(
        paths,
        vec![canonical.clone(), canonical.clone(), canonical],
        "al1: the link, the target and a read-only open through the link must all open one backend path"
    );
    let names = dir_names(dir.path());
    assert!(
        names.contains("ledger.cozo.open.lock") && !names.contains("alias.cozo.open.lock"),
        "al1: both spellings must share the target's sidecar, saw {names:?}"
    );
}

#[test]
fn dangling_store_symlink_is_refused_without_writes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("missing.cozo");
    let link = dir.path().join("ledger.cozo");
    file_symlink(&target, &link);
    let before = dir_names(dir.path());
    let writable = err_text(CozoStorage::new(&link));
    let read_only = err_text(CozoStorage::new_read_only(&link));
    let after = dir_names(dir.path());
    for (mode, text) in [("writable", &writable), ("read-only", &read_only)] {
        let text = text.as_deref().unwrap_or("<opened>");
        assert!(
            text.contains("symbolic link") && text.contains("refus"),
            "al2: a {mode} open through a dangling symlink must be refused by name, got {text:?}"
        );
    }
    assert!(
        !target.exists(),
        "al2: nothing may be created through the link"
    );
    assert_eq!(
        after, before,
        "al2: no store, journal or sidecar file may appear"
    );
}

fn joined_before_released(seen: &[Point]) -> bool {
    let joined = seen.iter().position(|p| *p == Point::WorkerJoined);
    let released = seen.iter().position(|p| *p == Point::GuardReleased);
    matches!((joined, released), (Some(j), Some(r)) if j < r)
}

#[test]
fn migration_worker_is_joined_before_the_guard_is_released() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let (seen, _hook) = record_points();
    drop(CozoStorage::new(&path).expect("wj1: the open migrates"));
    let seen = seen.borrow().clone();
    assert!(
        seen.contains(&Point::BeforeCommit),
        "wj1: the open must run the migration, saw {seen:?}"
    );
    assert!(
        joined_before_released(&seen),
        "wj1: the migration worker must be joined before the guard is released, saw {seen:?}"
    );
}

#[test]
fn aborted_migration_joins_its_worker_before_the_guard_is_released() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let seen: Seen = Default::default();
    let sink = seen.clone();
    let _hook = migration_hooks::install(move |point| {
        let fault = point == Point::AfterNodes;
        sink.borrow_mut().push(point);
        if fault {
            Err(miette::miette!("{FAULT}"))
        } else {
            Ok(())
        }
    });
    let text = err_text(CozoStorage::new(&path));
    assert!(
        text.as_deref().is_some_and(|t| t.contains(FAULT)),
        "wj2: the open must fail on the injected fault, got {text:?}"
    );
    let seen = seen.borrow().clone();
    assert!(
        joined_before_released(&seen),
        "wj2: an aborted migration must join its worker before the guard is released, saw {seen:?}"
    );
}

// ---- round 8: the guard outlives a held worker; one resolution for the guard ------

#[test]
fn held_worker_keeps_the_guard_until_it_exits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = v2_on_disk(dir.path(), &v2_standard());
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();
    let a_path = path.clone();
    let opener = std::thread::spawn(move || {
        migration_hooks::set_worker_exit_gate(Box::new(move || {
            let _ = release_rx.recv_timeout(HANG);
        }));
        migration_hooks::set_worker_exit_budget(Some(Duration::from_millis(300)));
        let result = open_result(&a_path);
        migration_hooks::set_worker_exit_budget(None);
        let _ = done_tx.send(result);
    });
    let first = done_rx
        .recv_timeout(HANG)
        .expect("wh1: the first open returns");
    let first = first.err().unwrap_or_else(|| "<opened>".to_string());
    assert!(
        first.contains("did not exit"),
        "wh1: the open must fail naming the worker that did not exit, got {first:?}"
    );
    assert!(
        !probe_lock(&path).expect("wh1: probe the sidecar"),
        "wh1: a second opener must stay excluded while the held worker has not exited"
    );
    release_tx.send(()).expect("wh1: release the worker");
    let second = open_result(&path);
    assert!(
        second.is_ok(),
        "wh1: the second opener must proceed once the worker has exited, got {second:?}"
    );
    opener.join().expect("wh1: opener thread");
}

#[test]
fn store_path_swapped_for_a_symlink_while_the_guard_is_taken_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.cozo");
    let other = dir.path().join("other.cozo");
    drop(CozoStorage::new(&path).expect("rs1: create the store"));
    drop(CozoStorage::new(&other).expect("rs1: create another store"));
    let swap_path = path.clone();
    let swap_target = other.clone();
    let mut swapped = false;
    let _hook = migration_hooks::install(move |point| {
        if point == Point::StoreResolved && !swapped {
            swapped = true;
            std::fs::remove_file(&swap_path).expect("rs1: remove the store file");
            file_symlink(&swap_target, &swap_path);
        }
        Ok(())
    });
    let text = err_text(CozoStorage::new(&path));
    assert!(
        text.as_deref().is_some_and(|t| t.contains("changed while")),
        "rs1: an open whose store path became a symlink between resolution and locking must be refused, got {text:?}"
    );
}
