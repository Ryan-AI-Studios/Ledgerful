//! CozoDB knowledge-graph queries for the `/api/*` endpoints.

use crate::commands::web::api::handlers::collect_recent_commits;
use crate::commands::web::types::{
    KgEdge, KgNode, KnowledgeGraphResponse, SecurityBoundariesResponse,
};
use crate::git::repo::open_repo;
use crate::git::status::get_repo_status;
use crate::impact::hotspots::query_file_complexities;
use crate::platform::urn::build_urn;
use crate::state::graph_kinds::NodeKind;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use crate::state::storage_cozo::CozoStorage;
use miette::Result;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum number of nodes returned by `/api/knowledge-graph`.
pub(crate) const KG_MAX_LIMIT: usize = 1000;

// Each script joins the `$ids` list on a bound column instead of testing
// membership, which compares every stored row with the whole list. The body is
// evaluated in the written order.
const STORED_NODES: &str = "ids[id] <- $ids\n?[id] := ids[id], *node{id}";
const NODES_NAMING_FILES: &str = "ids[path] <- $ids\n\
     ?[id] := *node{id, metadata}, path = maybe_get(metadata, 'source_file'), ids[path]";
// `edge` has no index on `target`: the second rule scans the edges once.
const NEIGHBOUR_NODES: &str = "ids[id] <- $ids\n\
     ?[nid] := ids[s], *edge{source: s, target: nid}, *node{id: nid}\n\
     ?[nid] := *edge{source: nid, target: t}, ids[t], *node{id: nid}";
const NODE_DETAILS: &str = "ids[id] <- $ids\n\
     ?[id, label, category, risk_score, metadata] := \
     ids[id], *node{id, label, category, risk_score, metadata}";
const EDGES_AMONG: &str = "ids[id] <- $ids\n\
     ?[source, target, relation, confidence, provenance_id] := \
     ids[source], *edge{source, target, relation, confidence, provenance_id}, ids[target]";

// ---------------------------------------------------------------------------
// Security boundaries endpoint
// ---------------------------------------------------------------------------

pub(crate) fn fetch_security_boundaries(layout: &Layout) -> Result<SecurityBoundariesResponse> {
    let storage = match StorageManager::open_read_only(layout) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("Storage not available for /api/security/boundaries: {e}");
            return Ok(empty_boundaries_response());
        }
    };

    let cozo = match storage.cozo() {
        Some(c) => c,
        None => {
            tracing::warn!("CozoDB not available for /api/security/boundaries");
            return Ok(empty_boundaries_response());
        }
    };

    let (counts, auth_nodes, boundary_edges, _) =
        crate::commands::security::assemble_security_boundaries(cozo)?;

    Ok(SecurityBoundariesResponse {
        meta: json!({ "counts": counts }),
        boundaries: json!({
            "auth_nodes": auth_nodes,
            "boundary_edges": boundary_edges,
        }),
    })
}

fn empty_boundaries_response() -> SecurityBoundariesResponse {
    SecurityBoundariesResponse {
        meta: json!({ "counts": {} }),
        boundaries: json!({
            "auth_nodes": [],
            "boundary_edges": [],
        }),
    }
}

// ---------------------------------------------------------------------------
// Knowledge-graph subgraph endpoint
// ---------------------------------------------------------------------------

pub(crate) fn fetch_knowledge_graph(
    layout: &Layout,
    limit: usize,
    focus_changed: bool,
) -> Result<KnowledgeGraphResponse> {
    let storage = match StorageManager::open_read_only(layout) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("Storage not available for /api/knowledge-graph: {e}");
            return Ok(empty_kg_response());
        }
    };

    let cozo = match storage.cozo() {
        Some(c) => c,
        None => {
            tracing::warn!("CozoDB not available for /api/knowledge-graph");
            return Ok(empty_kg_response());
        }
    };

    let changed_files = if focus_changed {
        collect_changed_file_paths(layout)
    } else {
        Vec::new()
    };
    let (node_ids, truncated) = select_node_ids(cozo, &changed_files, limit)?;
    let notice = cozo.graph_refresh_notice();

    if node_ids.is_empty() {
        return Ok(KnowledgeGraphResponse {
            truncated,
            notice,
            ..empty_kg_response()
        });
    }

    let mut nodes = fetch_node_details(cozo, &node_ids)?;
    let edges = fetch_edges_among(cozo, &node_ids)?;

    enrich_kg_nodes(layout, &mut nodes);

    Ok(KnowledgeGraphResponse {
        nodes,
        edges,
        truncated,
        notice,
    })
}

/// Enrich knowledge-graph nodes with SQLite-derived file paths and complexities.
/// This closes the gap between the backend node shape and the frontend graph
/// table, which expects top-level `file_path` and `complexity` fields.
fn enrich_kg_nodes(layout: &Layout, nodes: &mut [KgNode]) {
    let storage = match StorageManager::open_read_only_sqlite_only(layout) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("Storage not available for knowledge-graph enrichment: {e}");
            return;
        }
    };

    let file_paths: Vec<String> = nodes
        .iter()
        .filter(|n| n.category == "file")
        .filter_map(|n| {
            n.id.strip_prefix("urn:ledgerful:file:")
                .map(|s| s.to_string())
        })
        .collect();
    let symbol_paths: BTreeSet<String> = nodes
        .iter()
        .filter_map(symbol_key)
        .map(|(path, _)| path)
        .collect();

    // File nodes: complexity from the hotspots table, file path from the URN.
    if let Ok(complexities) = query_file_complexities(&storage, &file_paths, false) {
        for n in nodes.iter_mut().filter(|n| n.category == "file") {
            if let Some(p) = n.id.strip_prefix("urn:ledgerful:file:") {
                n.complexity = complexities.get(p).copied().unwrap_or(0);
            }
        }
    }

    // Symbol nodes: file path and cognitive complexity from project_symbols.
    for n in nodes.iter_mut() {
        if let Some((path, _)) = symbol_key(n)
            && n.file_path.is_empty()
        {
            n.file_path = path;
        }
    }
    if !symbol_paths.is_empty() {
        let placeholders = symbol_paths
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT pf.file_path, ps.qualified_name, ps.cognitive_complexity \
             FROM project_symbols ps \
             JOIN project_files pf ON ps.file_id = pf.id \
             WHERE pf.file_path IN ({})",
            placeholders
        );
        let conn = storage.get_connection();
        if let Ok(mut stmt) = conn.prepare(&sql) {
            let rows = stmt.query_map(rusqlite::params_from_iter(&symbol_paths), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i32>(2)?,
                ))
            });
            if let Ok(rows) = rows {
                let mut lookup: HashMap<(String, String), i32> = HashMap::new();
                for (path, qn, complexity) in rows.flatten() {
                    let highest = lookup.entry((path, qn)).or_insert(complexity);
                    *highest = complexity.max(*highest);
                }
                for n in nodes.iter_mut() {
                    if let Some(complexity) = symbol_key(n).and_then(|key| lookup.get(&key)) {
                        n.complexity = *complexity;
                    }
                }
            }
        }
    }
}

/// The file and qualified name of a symbol node, from its metadata.
fn symbol_key(node: &KgNode) -> Option<(String, String)> {
    if node.category != "symbol" {
        return None;
    }
    let text = |key: &str| {
        node.metadata
            .as_ref()?
            .get(key)?
            .as_str()
            .map(str::to_string)
    };
    Some((text("file_path")?, text("qualified_name")?))
}

fn empty_kg_response() -> KnowledgeGraphResponse {
    KnowledgeGraphResponse {
        nodes: Vec::new(),
        edges: Vec::new(),
        truncated: false,
        notice: None,
    }
}

fn collect_changed_file_paths(layout: &Layout) -> Vec<String> {
    let mut paths = HashSet::new();

    // Current working-tree changes.
    if let Ok(repo) = open_repo(layout.root.as_std_path())
        && let Ok(changes) = get_repo_status(&repo)
    {
        for change in changes {
            paths.insert(change.path.to_string_lossy().replace('\\', "/"));
        }
    }

    // Recent commits (last 7 days) for broader context.
    if let Ok(repo) = open_repo(layout.root.as_std_path())
        && let Ok(commits) = collect_recent_commits(&repo, 7, 1000)
    {
        for (_, files) in commits {
            for file in files {
                paths.insert(file);
            }
        }
    }

    paths.into_iter().collect()
}

/// Choose at most `limit` node ids, and say whether the limit left any out.
/// With no changed file in the graph, these are the highest-risk nodes.
fn select_node_ids(
    cozo: &CozoStorage,
    changed_files: &[String],
    limit: usize,
) -> Result<(Vec<String>, bool)> {
    let seeds = find_changed_nodes(cozo, changed_files);
    if seeds.is_empty() {
        fetch_top_risk_nodes(cozo, limit)
    } else {
        select_around(cozo, seeds, limit)
    }
}

/// File nodes of the changed files, and nodes whose metadata names one.
fn find_changed_nodes(cozo: &CozoStorage, changed_files: &[String]) -> BTreeSet<String> {
    let file_ids: Vec<String> = changed_files
        .iter()
        .map(|path| build_urn(NodeKind::File, path))
        .collect();

    let mut found = BTreeSet::new();
    for (script, values) in [
        (STORED_NODES, file_ids.as_slice()),
        (NODES_NAMING_FILES, changed_files),
    ] {
        match query_ids(cozo, script, values) {
            Ok(ids) => found.extend(ids),
            Err(e) => {
                tracing::warn!("Changed-node query failed for /api/knowledge-graph: {e}");
            }
        }
    }
    found
}

/// The seeds, then the nodes one hop away, then two hops, each group by id.
fn select_around(
    cozo: &CozoStorage,
    seeds: BTreeSet<String>,
    limit: usize,
) -> Result<(Vec<String>, bool)> {
    let mut selected: Vec<String> = seeds.iter().cloned().collect();
    let mut frontier = selected.clone();
    let mut seen = seeds;

    for _hop in 0..2 {
        if selected.len() > limit {
            break;
        }
        let next: Vec<String> = query_ids(cozo, NEIGHBOUR_NODES, &frontier)?
            .difference(&seen)
            .cloned()
            .collect();
        seen.extend(next.iter().cloned());
        selected.extend(next.iter().cloned());
        frontier = next;
    }

    let truncated = selected.len() > limit;
    selected.truncate(limit);
    Ok((selected, truncated))
}

/// Parameters binding `$ids` to one row per value.
fn id_rows_param(values: &[String]) -> BTreeMap<String, cozo::DataValue> {
    let rows: Vec<cozo::DataValue> = values
        .iter()
        .map(|value| {
            cozo::DataValue::List(Box::new(vec![cozo::DataValue::Str(value.as_str().into())]))
        })
        .collect();
    BTreeMap::from([("ids".to_string(), cozo::DataValue::List(Box::new(rows)))])
}

/// Run a script that joins `$ids` and returns one id column.
fn query_ids(cozo: &CozoStorage, script: &str, values: &[String]) -> Result<BTreeSet<String>> {
    if values.is_empty() {
        return Ok(BTreeSet::new());
    }
    let res = cozo.run_script_with_params(
        script,
        id_rows_param(values),
        cozo::ScriptMutability::Immutable,
    )?;
    Ok(res
        .rows
        .iter()
        .filter_map(|row| match row.first() {
            Some(cozo::DataValue::Str(id)) => Some(id.to_string()),
            _ => None,
        })
        .collect())
}

fn fetch_top_risk_nodes(cozo: &CozoStorage, limit: usize) -> Result<(Vec<String>, bool)> {
    // One row more than asked for shows that the limit left nodes out.
    let query = format!(
        "?[id, risk_score] := *node{{id, risk_score}} \n         :order -risk_score, id \n         :limit {}",
        limit.saturating_add(1)
    );
    let res = cozo.run_script(&query)?;
    let mut ids = Vec::new();
    for row in &res.rows {
        if let Some(cozo::DataValue::Str(id)) = row.first() {
            ids.push(id.to_string());
        }
    }
    let truncated = ids.len() > limit;
    ids.truncate(limit);
    Ok((ids, truncated))
}

fn fetch_node_details(cozo: &CozoStorage, ids: &[String]) -> Result<Vec<KgNode>> {
    let res = cozo.run_script_with_params(
        NODE_DETAILS,
        id_rows_param(ids),
        cozo::ScriptMutability::Immutable,
    )?;

    let mut nodes = Vec::with_capacity(res.rows.len());
    for row in &res.rows {
        if let (
            Some(cozo::DataValue::Str(id)),
            Some(cozo::DataValue::Str(label)),
            Some(cozo::DataValue::Str(category)),
            Some(cozo::DataValue::Num(cozo::Num::Float(risk_score))),
            maybe_meta,
        ) = (row.first(), row.get(1), row.get(2), row.get(3), row.get(4))
        {
            let metadata = maybe_meta.and_then(|v| match v {
                cozo::DataValue::Json(val) => serde_json::to_value(val).ok(),
                _ => None,
            });
            let file_path = node_file_path(category, id, label, &metadata);
            let complexity = node_complexity(&metadata);
            nodes.push(KgNode {
                id: id.to_string(),
                label: label.to_string(),
                category: category.to_string(),
                risk_score: *risk_score,
                file_path,
                complexity,
                metadata,
            });
        }
    }
    Ok(nodes)
}

/// Derive a displayable file path for a knowledge-graph node from its metadata
/// or URN. File nodes use their identifier as the path; everything else falls
/// back to any `source_file` recorded in metadata.
fn node_file_path(
    category: &str,
    id: &str,
    _label: &str,
    metadata: &Option<serde_json::Value>,
) -> String {
    if let Some(m) = metadata
        && let Some(s) = m.get("source_file").and_then(|v| v.as_str())
    {
        return s.to_string();
    }
    if category == "file"
        && let Some(suffix) = id.strip_prefix("urn:ledgerful:file:")
    {
        return suffix.to_string();
    }
    String::new()
}

fn node_complexity(metadata: &Option<serde_json::Value>) -> i32 {
    metadata
        .as_ref()
        .and_then(|m| m.get("complexity").and_then(|v| v.as_i64()))
        .unwrap_or(0) as i32
}

fn fetch_edges_among(cozo: &CozoStorage, ids: &[String]) -> Result<Vec<KgEdge>> {
    let res = cozo.run_script_with_params(
        EDGES_AMONG,
        id_rows_param(ids),
        cozo::ScriptMutability::Immutable,
    )?;

    let mut edges = Vec::with_capacity(res.rows.len());
    for row in &res.rows {
        if let (
            Some(cozo::DataValue::Str(source)),
            Some(cozo::DataValue::Str(target)),
            Some(cozo::DataValue::Str(relation)),
            confidence,
            provenance,
        ) = (row.first(), row.get(1), row.get(2), row.get(3), row.get(4))
        {
            let confidence = confidence.and_then(|v| match v {
                cozo::DataValue::Num(cozo::Num::Float(f)) => Some(*f),
                _ => None,
            });
            let provenance_id = provenance.and_then(|v| match v {
                cozo::DataValue::Str(s) => Some(s.to_string()),
                _ => None,
            });
            edges.push(KgEdge {
                source: source.to_string(),
                target: target.to_string(),
                relation: relation.to_string(),
                confidence,
                provenance_id,
            });
        }
    }
    Ok(edges)
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use crate::state::graph_kinds::EdgeKind;
    use crate::state::storage_cozo::{GraphEdge, GraphNode};

    #[test]
    fn node_file_path_prefers_metadata_source_file() {
        let meta = Some(json!({ "source_file": "policies/auth.cedar" }));
        assert_eq!(
            node_file_path("policy", "urn:ledgerful:policy:x", "auth", &meta),
            "policies/auth.cedar"
        );
    }

    #[test]
    fn node_file_path_derives_from_file_urn() {
        assert_eq!(
            node_file_path("file", "urn:ledgerful:file:src/lib.rs", "src/lib.rs", &None),
            "src/lib.rs"
        );
    }

    #[test]
    fn node_file_path_returns_empty_when_unavailable() {
        assert_eq!(
            node_file_path("service", "urn:ledgerful:service:svc", "svc", &None),
            ""
        );
    }

    #[test]
    fn node_complexity_reads_metadata_integer() {
        let meta = Some(json!({ "complexity": 42 }));
        assert_eq!(node_complexity(&meta), 42);
    }

    #[test]
    fn node_complexity_defaults_to_zero() {
        assert_eq!(node_complexity(&None), 0);
    }

    fn node(id: &str, risk_score: f64, metadata: Option<serde_json::Value>) -> GraphNode {
        GraphNode {
            id: id.to_string(),
            label: id.to_string(),
            category: NodeKind::File,
            risk_score,
            metadata,
        }
    }

    fn edge(source: &str, target: &str) -> GraphEdge {
        GraphEdge {
            source: source.to_string(),
            target: target.to_string(),
            relation: EdgeKind::DependsOn,
            confidence: 1.0,
            provenance_id: "seed".to_string(),
        }
    }

    const CHANGED: &str = "urn:ledgerful:file:src/zz.rs";
    const NAMING: &str = "urn:ledgerful:policy:p";
    const INBOUND: &str = "urn:ledgerful:config_key:in";
    const TWO_HOPS: &str = "urn:ledgerful:adr:two";
    const THREE_HOPS: &str = "urn:ledgerful:adr:three";
    const RISKY: &str = "urn:ledgerful:file:src/other.rs";

    fn seeded() -> CozoStorage {
        let cozo = CozoStorage::new_in_memory().expect("in-memory store");
        cozo.insert_nodes(&[
            node(CHANGED, 0.0, None),
            node(NAMING, 0.0, Some(json!({ "source_file": "src/zz.rs" }))),
            node(INBOUND, 0.0, Some(json!({ "effect": "permit" }))),
            node(TWO_HOPS, 0.0, None),
            node(THREE_HOPS, 0.0, None),
            node(RISKY, 0.9, None),
        ])
        .expect("nodes");
        cozo.insert_edges(&[
            edge(INBOUND, CHANGED),
            edge(INBOUND, TWO_HOPS),
            edge(TWO_HOPS, THREE_HOPS),
            edge(CHANGED, "urn:ledgerful:symbol:no_node"),
        ])
        .expect("edges");
        cozo
    }

    fn select(cozo: &CozoStorage, changed: &[&str], limit: usize) -> (Vec<String>, bool) {
        let changed: Vec<String> = changed.iter().map(|path| path.to_string()).collect();
        select_node_ids(cozo, &changed, limit).expect("selection")
    }

    #[test]
    fn select_node_ids__focus__orders_by_distance_then_id() {
        let cozo = seeded();
        let changed = ["src/zz.rs", "src/not_in_store.rs"];

        let (ids, truncated) = select(&cozo, &changed, 10);
        assert_eq!(ids, [CHANGED, NAMING, INBOUND, TWO_HOPS]);
        assert!(!truncated);

        let (ids, truncated) = select(&cozo, &changed, 4);
        assert_eq!(ids.len(), 4);
        assert!(!truncated);

        let (ids, truncated) = select(&cozo, &changed, 3);
        assert_eq!(ids, [CHANGED, NAMING, INBOUND]);
        assert!(truncated);

        let (ids, truncated) = select(&cozo, &changed, 1);
        assert_eq!(ids, [CHANGED]);
        assert!(truncated);
    }

    #[test]
    fn select_node_ids__no_changed_node__falls_back_to_risk() {
        let cozo = seeded();
        let unfocused = select(&cozo, &[], 2);
        assert_eq!(unfocused.0, [RISKY, THREE_HOPS]);
        assert!(unfocused.1);
        assert_eq!(select(&cozo, &["src/not_in_store.rs"], 2), unfocused);

        let (ids, truncated) = select(&cozo, &[], 6);
        assert_eq!(ids.len(), 6);
        assert!(!truncated);
    }

    #[test]
    fn knowledge_graph__one_name_in_two_files__each_node_has_its_own_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf-8");
        let state = root.join(".ledgerful").join("state");
        std::fs::create_dir_all(&state).expect("state dir");
        let storage = StorageManager::init(state.join("ledger.db").as_std_path()).expect("storage");
        let conn = storage.get_connection();
        for (path, complexity) in [("src/a.rs", 3), ("src/b.rs", 7)] {
            conn.execute(
                "INSERT INTO project_files (file_path, language, parse_status, last_indexed_at) \
                 VALUES (?1, 'Rust', 'OK', '2026-01-01')",
                [path],
            )
            .expect("file");
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, \
                 cognitive_complexity, last_indexed_at) \
                 VALUES (?1, 'load', 'load', 'Function', ?2, '2026-01-01')",
                [conn.last_insert_rowid(), complexity],
            )
            .expect("symbol");
        }
        let cozo = storage.cozo().expect("cozo");
        cozo.insert_nodes(&[
            crate::index::graph_loader::symbol_node("src/a.rs", "load", "load", "Function"),
            crate::index::graph_loader::symbol_node("src/b.rs", "load", "load", "Function"),
        ])
        .expect("nodes");
        storage.shutdown().expect("shutdown");

        let response =
            fetch_knowledge_graph(&Layout::new(&root), 10, false).expect("knowledge graph");
        let found: Vec<(&str, i32)> = response
            .nodes
            .iter()
            .map(|n| (n.file_path.as_str(), n.complexity))
            .collect();
        assert_eq!(found, [("src/a.rs", 3), ("src/b.rs", 7)]);
        assert_eq!(response.notice, None);
    }

    #[test]
    fn select_node_ids__empty_store__selects_nothing() {
        let cozo = CozoStorage::new_in_memory().expect("in-memory store");
        assert_eq!(select(&cozo, &["src/zz.rs"], 10), (Vec::new(), false));
    }

    #[test]
    fn fetch_details_and_edges__missing_id__is_skipped() {
        let cozo = seeded();
        let ids = [CHANGED, INBOUND, "urn:ledgerful:file:gone"].map(str::to_string);
        let nodes = fetch_node_details(&cozo, &ids).expect("nodes");
        let found: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(found, [INBOUND, CHANGED]);
        let edges = fetch_edges_among(&cozo, &ids).expect("edges");
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].source, INBOUND);
        assert_eq!(edges[0].target, CHANGED);
    }
}
