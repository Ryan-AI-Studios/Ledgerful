use crate::ledger::adr::DECISION_CONDITION;
use crate::platform::urn::{SYMBOL_URN_PREFIX, symbol_urn};
use crate::state::graph_kinds::{EdgeKind, NodeKind};
use crate::state::storage::StorageManager;
use crate::state::storage_cozo::{CozoStorage, GraphEdge, GraphNode};
use miette::{IntoDiagnostic, Result};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tracing::{debug, info};

#[derive(Debug, Clone)]
pub struct GraphStats {
    pub nodes_added: usize,
    pub edges_added: usize,
    pub files_indexed: usize,
    pub symbols_indexed: usize,
}

#[derive(Debug, Clone)]
pub struct Community {
    pub id: usize,
    pub node_ids: Vec<String>,
    pub size: usize,
}

/// Counters for each graph-load phase, used to assert idempotence in tests.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PhaseCounters {
    pub files: usize,
    pub symbols: usize,
    pub call_edges: usize,
    pub routes_nodes: usize,
    pub routes_edges: usize,
    pub dependencies_nodes: usize, // ADRs
    pub packages_nodes: usize,
    pub dependencies_edges: usize,
    pub deployments_nodes: usize,
    pub deployments_edges: usize,
    pub environment_model_nodes: usize,
    pub environment_config_nodes: usize,
    pub environment_edges: usize,
    pub observability_nodes: usize,
    pub observability_edges: usize,
    pub security_nodes: usize,
    pub security_edges: usize,
    pub test_nodes: usize,
    pub test_edges: usize,
    pub cross_surface_edges: usize,
}

#[allow(clippy::type_complexity)]
type RouteRow = (
    String,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

struct SymbolRef {
    file_path: String,
    qualified_name: String,
    symbol_name: String,
}

impl SymbolRef {
    fn urn(&self, kind: NodeKind) -> String {
        symbol_urn(kind, &self.file_path, &self.qualified_name)
    }
}

/// The node of one symbol, the same from a graph build and from `watch`.
pub(crate) fn symbol_node(
    file_path: &str,
    qualified_name: &str,
    symbol_name: &str,
    symbol_kind: &str,
) -> GraphNode {
    GraphNode {
        id: symbol_urn(NodeKind::Symbol, file_path, qualified_name),
        label: symbol_name.to_string(),
        category: NodeKind::Symbol,
        risk_score: 0.0,
        metadata: Some(json!({
            "kind": symbol_kind,
            "file_path": file_path.replace('\\', "/"),
            "qualified_name": qualified_name,
            "schema_version": "v1"
        })),
    }
}

/// The node of one transaction, the same from a commit and from a graph build.
pub(crate) fn transaction_node(
    tx_id: &str,
    category: &str,
    summary: &str,
    reason: &str,
) -> GraphNode {
    GraphNode {
        id: crate::platform::urn::build_urn(NodeKind::LedgerTransaction, tx_id),
        label: tx_id.to_string(),
        category: NodeKind::LedgerTransaction,
        risk_score: 0.0,
        metadata: Some(json!({
            "summary": summary,
            "reason": reason,
            "category": category,
        })),
    }
}

/// The one node that a name without a file stands for: an id, else a qualified
/// name, else a plain name. `Err` has the number of nodes that have it.
fn find_symbol_urn(
    symbols: &HashMap<i64, SymbolRef>,
    entity: &str,
) -> std::result::Result<String, usize> {
    let name = entity.strip_prefix(SYMBOL_URN_PREFIX).unwrap_or(entity);
    let urns = |wanted: fn(&SymbolRef, &str) -> bool| {
        symbols
            .values()
            .filter(|s| wanted(s, name))
            .map(|s| s.urn(NodeKind::Symbol))
            .collect::<BTreeSet<_>>()
    };
    let mut found = urns(|s, n| format!("{}::{}", s.file_path, s.qualified_name) == n);
    if found.is_empty() {
        found = urns(|s, n| s.qualified_name == n);
    }
    if found.is_empty() {
        found = urns(|s, n| s.symbol_name == n);
    }
    let count = found.len();
    match found.pop_first() {
        Some(urn) if count == 1 => Ok(urn),
        _ => Err(count),
    }
}

/// Internal context shared across graph load phases.
struct GraphLoadContext<'a> {
    storage: &'a StorageManager,
    cozo: &'a CozoStorage,
    provenance_id: &'a str,
    config: &'a crate::config::model::Config,
    counters: PhaseCounters,
    // By `project_symbols.id`, loaded with the symbol nodes.
    symbols: HashMap<i64, SymbolRef>,
    // Intermediate data for cross-phase linking (security cross-surface pass).
    route_rows: Vec<RouteRow>,
    adr_nodes: Vec<GraphNode>,
    config_nodes: Vec<GraphNode>,
    policy_nodes: Vec<GraphNode>,
    deploy_manifests: Vec<String>,
}

/// Build a native graph in CozoDB by reading from SQLite tables.
pub fn build_native_graph(
    storage: &StorageManager,
    cozo: &CozoStorage,
    provenance_id: &str,
    config: &crate::config::model::Config,
) -> Result<GraphStats> {
    let mut ctx = GraphLoadContext {
        storage,
        cozo,
        provenance_id,
        config,
        counters: PhaseCounters::default(),
        symbols: HashMap::new(),
        route_rows: Vec::new(),
        adr_nodes: Vec::new(),
        config_nodes: Vec::new(),
        policy_nodes: Vec::new(),
        deploy_manifests: Vec::new(),
    };

    drop_node_text_index(cozo);
    // Readers ask for a refresh until the last phase has written, so a build
    // that stops half way does not count as a graph.
    let build = cozo.start_graph_build()?;
    remove_symbol_rows(cozo, provenance_id)?;

    let files_indexed = phase_files(&mut ctx)?;
    let symbols_indexed = phase_symbols(&mut ctx)?;
    phase_call_edges(&mut ctx)?;
    phase_routes(&mut ctx)?;
    phase_cargo_dependencies(&mut ctx)?;
    phase_dependencies(&mut ctx)?;
    phase_test_mappings(&mut ctx)?;
    phase_deployments(&mut ctx)?;
    phase_environment(&mut ctx)?;
    phase_observability(&mut ctx)?;
    phase_security(&mut ctx)?;
    cozo.run_script(REMOVE_EDGES_WITHOUT_SYMBOL)?;
    cozo.finish_graph_build(&build)?;

    info!(
        "Native graph built: {} files, {} symbols, {} edges, {} endpoints, {} ADRs, {} packages, {} tests, {} deploy nodes, \
         {} models, {} config_keys, {} obs, {} security nodes, {} cross-surface edges",
        files_indexed,
        symbols_indexed,
        ctx.counters.call_edges
            + ctx.counters.routes_edges
            + ctx.counters.dependencies_edges
            + ctx.counters.test_edges
            + ctx.counters.deployments_edges
            + ctx.counters.environment_edges
            + ctx.counters.observability_edges
            + ctx.counters.security_edges,
        ctx.counters.routes_nodes,
        ctx.counters.dependencies_nodes, // ADR count
        ctx.counters.packages_nodes,
        ctx.counters.test_nodes,
        ctx.counters.deployments_nodes, // includes services + owners/queues/topics/rpc
        ctx.counters.environment_model_nodes,
        ctx.counters.environment_config_nodes,
        ctx.counters.observability_nodes,
        ctx.counters.security_nodes, // includes policies + principals/actions/resources
        ctx.counters.cross_surface_edges,
    );

    Ok(GraphStats {
        nodes_added: files_indexed
            + symbols_indexed
            + ctx.counters.routes_nodes
            + ctx.counters.dependencies_nodes
            + ctx.counters.packages_nodes
            + ctx.counters.test_nodes
            + ctx.counters.deployments_nodes
            + ctx.counters.environment_model_nodes
            + ctx.counters.environment_config_nodes
            + ctx.counters.observability_nodes
            + ctx.counters.security_nodes,
        edges_added: ctx.counters.call_edges
            + ctx.counters.routes_edges
            + ctx.counters.dependencies_edges
            + ctx.counters.test_edges
            + ctx.counters.deployments_edges
            + ctx.counters.environment_edges
            + ctx.counters.observability_edges
            + ctx.counters.security_edges,
        files_indexed,
        symbols_indexed,
    })
}

/// No query reads the label text index that older releases created, and every
/// node write pays for it (0744). Only a graph build drops it, never `ask`.
fn drop_node_text_index(cozo: &CozoStorage) {
    if cozo.is_read_only() {
        return;
    }
    let dropped = cozo.get_indices("node").and_then(|indices| {
        if indices.iter().any(|name| name == "fts_idx") {
            cozo.run_script("::fts drop node:fts_idx")?;
        }
        Ok(())
    });
    if let Err(e) = dropped {
        tracing::warn!("Failed to drop the unused node text index: {e}");
    }
}

/// The edges at a symbol or test that a build or `watch` wrote.
const REMOVE_OWNED_EDGES: &str = r#"
at_symbol[source, target, relation] := *edge{source, target, relation}, starts_with(source, "urn:ledgerful:symbol:")
at_symbol[source, target, relation] := *edge{source, target, relation}, starts_with(target, "urn:ledgerful:symbol:")
at_symbol[source, target, relation] := *edge{source, target, relation}, starts_with(source, "urn:ledgerful:test:")
at_symbol[source, target, relation] := *edge{source, target, relation}, starts_with(target, "urn:ledgerful:test:")
?[source, target, relation] := at_symbol[source, target, relation], *edge{source, target, relation, provenance_id}, provenance_id in $owners
:rm edge {source, target, relation}
"#;

const REMOVE_SYMBOL_NODES: &str = r#"
?[id] := *node{id}, starts_with(id, "urn:ledgerful:symbol:")
?[id] := *node{id}, starts_with(id, "urn:ledgerful:test:")
:rm node {id}
"#;

/// Edges of any owner whose symbol or test is gone, and every edge to
/// `urn:ledgerful:transaction:`, which older builds wrote and no node has.
const REMOVE_EDGES_WITHOUT_SYMBOL: &str = r#"
?[source, target, relation] := *edge{source, target, relation}, starts_with(source, "urn:ledgerful:symbol:"), not *node{id: source}
?[source, target, relation] := *edge{source, target, relation}, starts_with(target, "urn:ledgerful:symbol:"), not *node{id: target}
?[source, target, relation] := *edge{source, target, relation}, starts_with(source, "urn:ledgerful:test:"), not *node{id: source}
?[source, target, relation] := *edge{source, target, relation}, starts_with(target, "urn:ledgerful:test:"), not *node{id: target}
?[source, target, relation] := *edge{source, target, relation}, starts_with(target, "urn:ledgerful:transaction:")
:rm edge {source, target, relation}
"#;

/// Remove what an earlier build wrote for symbols and tests. The build only
/// adds, so without this a removed function would stay for ever.
fn remove_symbol_rows(cozo: &CozoStorage, provenance_id: &str) -> Result<()> {
    let owners = [provenance_id, "native_kg", "incremental_sync"]
        .iter()
        .map(|owner| cozo::DataValue::Str((*owner).into()))
        .collect();
    let params = BTreeMap::from([(
        "owners".to_string(),
        cozo::DataValue::List(Box::new(owners)),
    )]);
    cozo.run_script_with_params(REMOVE_OWNED_EDGES, params, cozo::ScriptMutability::Mutable)?;
    cozo.run_script(REMOVE_SYMBOL_NODES)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 1 — File nodes
// ---------------------------------------------------------------------------
fn phase_files(ctx: &mut GraphLoadContext) -> Result<usize> {
    let conn = ctx.storage.get_connection();
    let mut file_stmt = conn
        .prepare("SELECT file_path, language FROM project_files WHERE parse_status != 'DELETED'")
        .into_diagnostic()?;

    let file_rows: Vec<(String, Option<String>)> = file_stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(file_stmt);

    let mut node_batch = Vec::new();
    let mut files_indexed = 0usize;
    for (file_path, language) in &file_rows {
        let metadata = json!({ "language": language, "schema_version": "v1" });
        let id = crate::platform::urn::build_urn(NodeKind::File, file_path);
        node_batch.push(GraphNode {
            id,
            label: file_path.clone(),
            category: NodeKind::File,
            risk_score: 0.0,
            metadata: Some(metadata),
        });
        files_indexed += 1;
    }

    ctx.cozo.insert_nodes(&node_batch)?;
    ctx.counters.files = files_indexed;
    Ok(files_indexed)
}

// ---------------------------------------------------------------------------
// Phase 2 — Symbol nodes
// ---------------------------------------------------------------------------
fn phase_symbols(ctx: &mut GraphLoadContext) -> Result<usize> {
    let conn = ctx.storage.get_connection();
    let mut sym_stmt = conn
        .prepare(
            "SELECT ps.id, ps.qualified_name, ps.symbol_name, ps.symbol_kind, pf.file_path \
             FROM project_symbols ps \
             JOIN project_files pf ON ps.file_id = pf.id \
             WHERE pf.parse_status != 'DELETED'",
        )
        .into_diagnostic()?;

    let sym_rows: Vec<(i64, String, String, String, String)> = sym_stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(sym_stmt);

    let mut node_batch = Vec::new();
    for (id, qualified_name, symbol_name, symbol_kind, file_path) in sym_rows {
        node_batch.push(symbol_node(
            &file_path,
            &qualified_name,
            &symbol_name,
            &symbol_kind,
        ));
        ctx.symbols.insert(
            id,
            SymbolRef {
                file_path,
                qualified_name,
                symbol_name,
            },
        );
    }
    let symbols_indexed = node_batch.len();

    ctx.cozo.insert_nodes(&node_batch)?;
    ctx.counters.symbols = symbols_indexed;
    Ok(symbols_indexed)
}

// ---------------------------------------------------------------------------
// Phase 3 — Call edges (structural_edges)
// ---------------------------------------------------------------------------
fn phase_call_edges(ctx: &mut GraphLoadContext) -> Result<()> {
    let conn = ctx.storage.get_connection();
    // A call without a callee id is unresolved and makes no edge: its text
    // would land on whatever symbol happens to have that name.
    let mut edge_stmt = conn
        .prepare(
            "SELECT caller_symbol_id, callee_symbol_id FROM structural_edges \
             WHERE callee_symbol_id IS NOT NULL",
        )
        .into_diagnostic()?;

    let edge_rows: Vec<(i64, i64)> = edge_stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(edge_stmt);

    let mut edge_batch = Vec::new();
    for (caller, callee) in &edge_rows {
        let (Some(source), Some(target)) = (ctx.symbols.get(caller), ctx.symbols.get(callee))
        else {
            continue;
        };
        edge_batch.push(GraphEdge {
            source: source.urn(NodeKind::Symbol),
            target: target.urn(NodeKind::Symbol),
            relation: EdgeKind::Calls,
            confidence: 1.0,
            provenance_id: ctx.provenance_id.to_string(),
        });
    }

    ctx.cozo.insert_edges(&edge_batch)?;
    ctx.counters.call_edges = edge_batch.len();
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 4 — Routes / endpoints
// ---------------------------------------------------------------------------
fn phase_routes(ctx: &mut GraphLoadContext) -> Result<()> {
    let conn = ctx.storage.get_connection();
    let mut route_stmt = conn
        .prepare(
            "SELECT \
             ar.method, ar.path_pattern, ps.id, \
             ar.auth_requirements, ar.schema_refs, ar.owning_service, ar.consumers \
             FROM api_routes ar \
             LEFT JOIN project_symbols ps ON ar.handler_symbol_id = ps.id",
        )
        .into_diagnostic()?;

    let route_rows: Vec<RouteRow> = route_stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(route_stmt);

    let mut endpoint_nodes = Vec::new();
    let mut endpoint_edges = Vec::new();

    for (method, path, qn_opt, auth_json, schema_json, service_opt, consumers_json) in &route_rows {
        let endpoint_id = format!("urn:ledgerful:endpoint:{}:{}", method, path);
        let metadata = json!({
            "method": method,
            "path": path,
            "schema_version": "v1",
            "auth": auth_json,
            "schemas": schema_json,
        });

        endpoint_nodes.push(GraphNode {
            id: endpoint_id.clone(),
            label: format!("{} {}", method, path),
            category: NodeKind::Endpoint,
            risk_score: 0.0,
            metadata: Some(metadata),
        });

        if let Some(handler) = qn_opt.and_then(|id| ctx.symbols.get(&id)) {
            endpoint_edges.push(GraphEdge {
                source: handler.urn(NodeKind::Symbol),
                target: endpoint_id.clone(),
                relation: EdgeKind::Handles,
                confidence: 1.0,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }

        if let Some(service) = service_opt {
            let service_urn = crate::platform::urn::build_urn(NodeKind::Service, service);
            endpoint_edges.push(GraphEdge {
                source: service_urn,
                target: endpoint_id.clone(),
                relation: EdgeKind::Owns,
                confidence: 1.0,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }

        if let Some(auth_reqs_raw) = auth_json
            && let Ok(auth_reqs) = serde_json::from_str::<Vec<String>>(auth_reqs_raw)
        {
            for auth in auth_reqs {
                let auth_urn = crate::platform::urn::build_urn(NodeKind::SecurityBoundary, &auth);
                endpoint_edges.push(GraphEdge {
                    source: endpoint_id.clone(),
                    target: auth_urn,
                    relation: EdgeKind::Authenticates,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
        }

        if let Some(consumers_raw) = consumers_json
            && let Ok(consumers) = serde_json::from_str::<Vec<String>>(consumers_raw)
        {
            for consumer in consumers {
                let consumer_urn = if consumer.starts_with("urn:") {
                    consumer
                } else {
                    crate::platform::urn::build_urn(NodeKind::Service, &consumer)
                };
                endpoint_edges.push(GraphEdge {
                    source: consumer_urn,
                    target: endpoint_id.clone(),
                    relation: EdgeKind::Consumes,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
        }

        if let Some(schemas_raw) = schema_json
            && let Ok(schemas) = serde_json::from_str::<Vec<String>>(schemas_raw)
        {
            for schema in schemas {
                let schema_urn = crate::platform::urn::build_urn(NodeKind::DataModel, &schema);
                endpoint_edges.push(GraphEdge {
                    source: endpoint_id.clone(),
                    target: schema_urn,
                    relation: EdgeKind::Handles,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
        }
    }

    ctx.cozo.insert_nodes(&endpoint_nodes)?;
    ctx.cozo.insert_edges(&endpoint_edges)?;

    ctx.counters.routes_nodes = endpoint_nodes.len();
    ctx.counters.routes_edges = endpoint_edges.len();
    ctx.route_rows = route_rows;
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 5 — Dependencies / ADR metadata (current code has ADR here; dependency
// lock-file parsing is reserved for a future track).
// ---------------------------------------------------------------------------
fn phase_dependencies(ctx: &mut GraphLoadContext) -> Result<()> {
    let conn = ctx.storage.get_connection();
    // Every decision, with or without metadata: the list shows one as proposed
    // at once. One of a linked project is here only with metadata of its own.
    let mut adr_stmt = conn
        .prepare(&format!(
            "SELECT le.tx_id, COALESCE(am.status, 'proposed'), am.owner, am.supersedes, \
                    am.affected_entities, le.summary, le.reason, le.category \
             FROM ledger_entries le \
             LEFT JOIN adr_metadata am ON am.adr_id = le.tx_id \
             WHERE {DECISION_CONDITION} AND (am.adr_id IS NOT NULL OR le.origin != 'SIBLING')"
        ))
        .into_diagnostic()?;

    #[allow(clippy::type_complexity)]
    let adr_rows: Vec<(
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
    )> = adr_stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(adr_stmt);

    let mut adr_nodes = Vec::new();
    let mut adr_edges = Vec::new();
    let mut tx_nodes = Vec::new();

    for (adr_id, status, owner, supersedes, affected, summary, reason, category) in &adr_rows {
        let urn = format!("urn:ledgerful:adr:{}", adr_id);
        adr_nodes.push(GraphNode {
            id: urn.clone(),
            label: format!("ADR: {}", summary),
            category: NodeKind::Adr,
            risk_score: 0.0,
            metadata: Some(json!({"status": status, "owner": owner, "schema_version": "v1"})),
        });

        // A commit writes this node, but a store that was made again lacks it.
        let tx_node = transaction_node(adr_id, category, summary, reason);
        adr_edges.push(GraphEdge {
            source: urn.clone(),
            target: tx_node.id.clone(),
            relation: EdgeKind::Governs,
            confidence: 1.0,
            provenance_id: ctx.provenance_id.to_string(),
        });
        tx_nodes.push(tx_node);

        if let Some(old_adr_id) = supersedes {
            let old_urn = format!("urn:ledgerful:adr:{}", old_adr_id);
            adr_edges.push(GraphEdge {
                source: urn.clone(),
                target: old_urn,
                relation: EdgeKind::Supersedes,
                confidence: 1.0,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }

        if let Some(affected_json) = affected
            && let Ok(entities) = serde_json::from_str::<Vec<String>>(affected_json)
        {
            for entity in entities {
                let found = if entity.starts_with("urn:") && !entity.starts_with(SYMBOL_URN_PREFIX)
                {
                    Ok(entity.clone())
                } else if !entity.starts_with("urn:")
                    && (entity.contains('/') || entity.ends_with(".rs") || entity.ends_with(".ts"))
                {
                    Ok(crate::platform::urn::build_urn(NodeKind::File, &entity))
                } else {
                    find_symbol_urn(&ctx.symbols, &entity)
                };
                let entity_urn = match found {
                    Ok(urn) => urn,
                    // Often a word that names no code at all.
                    Err(0) => {
                        tracing::debug!("Decision record {adr_id} names no symbol: '{entity}'");
                        continue;
                    }
                    Err(count) => {
                        tracing::warn!(
                            "Decision record {adr_id} is not linked to '{entity}': \
                             {count} symbols have that name, and it must be exactly one. \
                             Name it as urn:ledgerful:symbol:<file>::<name>"
                        );
                        continue;
                    }
                };
                adr_edges.push(GraphEdge {
                    source: urn.clone(),
                    target: entity_urn,
                    relation: EdgeKind::Governs,
                    confidence: 0.9,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
        }
    }

    ctx.cozo.insert_nodes(&adr_nodes)?;
    ctx.cozo.insert_nodes(&tx_nodes)?;
    ctx.cozo.insert_edges(&adr_edges)?;

    ctx.counters.dependencies_nodes = adr_nodes.len();
    ctx.counters.dependencies_edges = adr_edges.len();
    ctx.adr_nodes = adr_nodes;
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 6 — Deployments (declared services)
// ---------------------------------------------------------------------------
fn phase_deployments(ctx: &mut GraphLoadContext) -> Result<()> {
    let mut service_nodes = Vec::new();
    let mut service_edges = Vec::new();
    for ds in &ctx.config.services.definitions {
        let urn = crate::platform::urn::build_urn(NodeKind::Service, &ds.name);
        service_nodes.push(GraphNode {
            id: urn.clone(),
            label: format!("Service: {}", ds.name),
            category: NodeKind::Service,
            risk_score: 0.0,
            metadata: Some(json!({
                "root": ds.root,
                "runtime_name": ds.runtime_name,
                "schema_version": "v1"
            })),
        });
        for owner in &ds.owners {
            let owner_urn = crate::platform::urn::build_urn(NodeKind::Role, owner);
            service_nodes.push(GraphNode {
                id: owner_urn.clone(),
                label: format!("Owner: {}", owner),
                category: NodeKind::Role,
                risk_score: 0.0,
                metadata: Some(json!({"schema_version": "v1"})),
            });
            service_edges.push(GraphEdge {
                source: owner_urn,
                target: urn.clone(),
                relation: EdgeKind::Owns,
                confidence: 1.0,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }

        for queue in &ds.queues {
            let q_urn = crate::platform::urn::build_urn(NodeKind::ObservabilitySignal, queue);
            service_nodes.push(GraphNode {
                id: q_urn.clone(),
                label: format!("Queue: {}", queue),
                category: NodeKind::ObservabilitySignal,
                risk_score: 0.0,
                metadata: Some(json!({"kind": "queue", "name": queue, "schema_version": "v1"})),
            });
            service_edges.push(GraphEdge {
                source: urn.clone(),
                target: q_urn,
                relation: EdgeKind::DependsOn,
                confidence: 1.0,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }
        for topic in &ds.topics {
            let t_urn = crate::platform::urn::build_urn(NodeKind::ObservabilitySignal, topic);
            service_nodes.push(GraphNode {
                id: t_urn.clone(),
                label: format!("Topic: {}", topic),
                category: NodeKind::ObservabilitySignal,
                risk_score: 0.0,
                metadata: Some(json!({"kind": "topic", "name": topic, "schema_version": "v1"})),
            });
            service_edges.push(GraphEdge {
                source: urn.clone(),
                target: t_urn,
                relation: EdgeKind::DependsOn,
                confidence: 1.0,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }
        for rpc in &ds.rpc_endpoints {
            let r_urn = crate::platform::urn::build_urn(NodeKind::Endpoint, rpc);
            service_nodes.push(GraphNode {
                id: r_urn.clone(),
                label: format!("RPC: {}", rpc),
                category: NodeKind::Endpoint,
                risk_score: 0.0,
                metadata: Some(json!({"kind": "rpc", "name": rpc, "schema_version": "v1"})),
            });
            service_edges.push(GraphEdge {
                source: urn.clone(),
                target: r_urn,
                relation: EdgeKind::Calls,
                confidence: 1.0,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }
    }
    ctx.cozo.insert_nodes(&service_nodes)?;
    ctx.cozo.insert_edges(&service_edges)?;

    ctx.counters.deployments_nodes = service_nodes.len();
    ctx.counters.deployments_edges = service_edges.len();
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 7 — Environment (data models + env declarations)
// ---------------------------------------------------------------------------
fn phase_environment(ctx: &mut GraphLoadContext) -> Result<()> {
    let conn = ctx.storage.get_connection();

    // --- Data Models ---
    let mut model_stmt = conn
        .prepare(
            "SELECT dm.model_name, dm.language, dm.model_kind, dm.fields, pf.file_path \
             FROM data_models dm \
             JOIN project_files pf ON dm.model_file_id = pf.id",
        )
        .into_diagnostic()?;
    let model_rows: Vec<(String, String, String, Option<String>, String)> = model_stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(model_stmt);

    let mut model_nodes = Vec::new();
    let mut model_edges = Vec::new();
    for (name, lang, kind, fields, file_path) in &model_rows {
        let urn = crate::platform::urn::build_urn(NodeKind::DataModel, name);
        model_nodes.push(GraphNode {
            id: urn.clone(),
            label: format!("Model: {}", name),
            category: NodeKind::DataModel,
            risk_score: 0.0,
            metadata: Some(
                json!({"language": lang, "kind": kind, "fields": fields, "schema_version": "v1"}),
            ),
        });

        let file_urn = crate::platform::urn::build_urn(NodeKind::File, file_path);
        model_edges.push(GraphEdge {
            source: urn.clone(),
            target: file_urn,
            relation: EdgeKind::DependsOn,
            confidence: 1.0,
            provenance_id: ctx.provenance_id.to_string(),
        });

        for ds in &ctx.config.services.definitions {
            let root_norm = ds.root.replace('\\', "/");
            let file_norm = file_path.replace('\\', "/");
            if file_norm.starts_with(&root_norm) {
                let svc_urn = crate::platform::urn::build_urn(NodeKind::Service, &ds.name);
                model_edges.push(GraphEdge {
                    source: svc_urn,
                    target: urn.clone(),
                    relation: EdgeKind::Owns,
                    confidence: 0.9,
                    provenance_id: ctx.provenance_id.to_string(),
                });
                break;
            }
        }
    }

    // --- Env Declarations ---
    let mut env_stmt = conn
        .prepare(
            "SELECT ed.var_name, ed.source_kind, ed.is_secret, ed.owner, pf.file_path \
             FROM env_declarations ed \
             JOIN project_files pf ON ed.source_file_id = pf.id",
        )
        .into_diagnostic()?;
    let env_rows: Vec<(String, String, i32, Option<String>, String)> = env_stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(env_stmt);

    let mut config_nodes = Vec::new();
    let mut config_edges = Vec::new();
    for (var_name, source_kind, is_secret, owner, file_path) in &env_rows {
        let urn = crate::platform::urn::build_urn(NodeKind::ConfigKey, var_name);
        config_nodes.push(GraphNode {
            id: urn.clone(),
            label: format!("Config: {}", var_name),
            category: NodeKind::ConfigKey,
            risk_score: 0.0,
            metadata: Some(json!({
                "source_kind": source_kind,
                "is_secret": is_secret == &1,
                "owner": owner,
                "schema_version": "v1"
            })),
        });

        let file_urn = crate::platform::urn::build_urn(NodeKind::File, file_path);
        config_edges.push(GraphEdge {
            source: urn.clone(),
            target: file_urn,
            relation: EdgeKind::DependsOn,
            confidence: 1.0,
            provenance_id: ctx.provenance_id.to_string(),
        });

        for ds in &ctx.config.services.definitions {
            let root_norm = ds.root.replace('\\', "/");
            let file_norm = file_path.replace('\\', "/");
            if file_norm.starts_with(&root_norm) {
                let svc_urn = crate::platform::urn::build_urn(NodeKind::Service, &ds.name);
                config_edges.push(GraphEdge {
                    source: svc_urn,
                    target: urn.clone(),
                    relation: EdgeKind::Configures,
                    confidence: 0.9,
                    provenance_id: ctx.provenance_id.to_string(),
                });
                break;
            }
        }
    }

    ctx.cozo.insert_nodes(&model_nodes)?;
    ctx.cozo.insert_edges(&model_edges)?;
    ctx.cozo.insert_nodes(&config_nodes)?;
    ctx.cozo.insert_edges(&config_edges)?;

    let env_edges = model_edges.len() + config_edges.len();
    ctx.counters.environment_model_nodes = model_nodes.len();
    ctx.counters.environment_config_nodes = config_nodes.len();
    ctx.counters.environment_edges = env_edges;
    ctx.config_nodes = config_nodes;
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 8 — Observability (OpenSLO)
// ---------------------------------------------------------------------------
fn phase_observability(ctx: &mut GraphLoadContext) -> Result<()> {
    let mut obs_nodes = Vec::new();
    let mut obs_edges = Vec::new();
    let obs_dir = ctx.storage.root_path().join("observability");
    if obs_dir.exists()
        && let Ok(entries) = std::fs::read_dir(obs_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("yml")
                || path.extension().and_then(|e| e.to_str()) == Some("yaml")
            {
                let content = match std::fs::read_to_string(&path) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!("Failed to read observability file {:?}: {}", path, e);
                        continue;
                    }
                };
                let abs_str = path.to_string_lossy().replace('\\', "/");
                let root_prefix = format!(
                    "{}/",
                    ctx.storage
                        .root_path()
                        .as_str()
                        .replace('\\', "/")
                        .trim_end_matches('/')
                );
                let source_file = abs_str
                    .strip_prefix(&root_prefix)
                    .unwrap_or(&abs_str)
                    .to_string();
                match crate::observability::openslo::parse_openslo(&content) {
                    Ok(entities) => {
                        for mut entity in entities {
                            if let serde_json::Value::Object(ref mut m) = entity.metadata {
                                m.insert(
                                    "source_file".to_string(),
                                    serde_json::Value::String(source_file.clone()),
                                );
                            }
                            match entity.kind.as_str() {
                                "Service" => {
                                    obs_nodes.push(GraphNode {
                                        id: entity.urn.clone(),
                                        label: format!("Service: {}", entity.name),
                                        category: NodeKind::Service,
                                        risk_score: 0.0,
                                        metadata: Some(entity.metadata.clone()),
                                    });

                                    if let Some(ref owner) = entity.owner {
                                        let owner_urn =
                                            crate::platform::urn::build_urn(NodeKind::Role, owner);
                                        obs_nodes.push(GraphNode {
                                            id: owner_urn.clone(),
                                            label: format!("Owner: {}", owner),
                                            category: NodeKind::Role,
                                            risk_score: 0.0,
                                            metadata: Some(json!({"schema_version": "v1"})),
                                        });

                                        obs_edges.push(GraphEdge {
                                            source: owner_urn,
                                            target: entity.urn.clone(),
                                            relation: EdgeKind::Owns,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }
                                }
                                "SLI" => {
                                    obs_nodes.push(GraphNode {
                                        id: entity.urn.clone(),
                                        label: format!("SLI: {}", entity.name),
                                        category: NodeKind::Metric,
                                        risk_score: 0.0,
                                        metadata: Some(entity.metadata.clone()),
                                    });

                                    if let Some(ref service_name) = entity.service_name {
                                        let svc_urn = crate::platform::urn::build_urn(
                                            NodeKind::Service,
                                            service_name,
                                        );
                                        obs_edges.push(GraphEdge {
                                            source: entity.urn.clone(),
                                            target: svc_urn,
                                            relation: EdgeKind::Monitors,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }

                                    for metric in &entity.metrics {
                                        obs_nodes.push(GraphNode {
                                            id: metric.urn.clone(),
                                            label: format!("Metric: {}", metric.name),
                                            category: NodeKind::Metric,
                                            risk_score: 0.0,
                                            metadata: Some(json!({
                                                "query": metric.query,
                                                "source": metric.source,
                                                "schema_version": "v1",
                                                "source_file": source_file,
                                            })),
                                        });

                                        obs_edges.push(GraphEdge {
                                            source: entity.urn.clone(),
                                            target: metric.urn.clone(),
                                            relation: EdgeKind::DependsOn,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }
                                }
                                "SLO" => {
                                    obs_nodes.push(GraphNode {
                                        id: entity.urn.clone(),
                                        label: format!("SLO: {}", entity.name),
                                        category: NodeKind::Slo,
                                        risk_score: 0.0,
                                        metadata: Some(entity.metadata.clone()),
                                    });

                                    if let Some(ref service_name) = entity.service_name {
                                        let svc_urn = crate::platform::urn::build_urn(
                                            NodeKind::Service,
                                            service_name,
                                        );
                                        obs_edges.push(GraphEdge {
                                            source: entity.urn.clone(),
                                            target: svc_urn,
                                            relation: EdgeKind::Monitors,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }

                                    for metric in &entity.metrics {
                                        obs_nodes.push(GraphNode {
                                            id: metric.urn.clone(),
                                            label: format!("Metric: {}", metric.name),
                                            category: NodeKind::Metric,
                                            risk_score: 0.0,
                                            metadata: Some(json!({
                                                "query": metric.query,
                                                "source": metric.source,
                                                "schema_version": "v1",
                                                "source_file": source_file,
                                            })),
                                        });

                                        obs_edges.push(GraphEdge {
                                            source: entity.urn.clone(),
                                            target: metric.urn.clone(),
                                            relation: EdgeKind::DependsOn,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }

                                    for alert_policy in &entity.alerts {
                                        let ap_urn = crate::platform::urn::build_urn(
                                            NodeKind::Alert,
                                            alert_policy,
                                        );
                                        obs_edges.push(GraphEdge {
                                            source: ap_urn,
                                            target: entity.urn.clone(),
                                            relation: EdgeKind::AlertsOn,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }

                                    if let Some(ref owner) = entity.owner {
                                        let owner_urn =
                                            crate::platform::urn::build_urn(NodeKind::Role, owner);
                                        obs_nodes.push(GraphNode {
                                            id: owner_urn.clone(),
                                            label: format!("Owner: {}", owner),
                                            category: NodeKind::Role,
                                            risk_score: 0.0,
                                            metadata: Some(json!({"schema_version": "v1"})),
                                        });

                                        obs_edges.push(GraphEdge {
                                            source: owner_urn,
                                            target: entity.urn.clone(),
                                            relation: EdgeKind::Owns,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }
                                }
                                "DataSource" => {
                                    obs_nodes.push(GraphNode {
                                        id: entity.urn.clone(),
                                        label: format!("DataSource: {}", entity.name),
                                        category: NodeKind::ObservabilitySignal,
                                        risk_score: 0.0,
                                        metadata: Some(entity.metadata.clone()),
                                    });
                                }
                                "AlertPolicy" => {
                                    obs_nodes.push(GraphNode {
                                        id: entity.urn.clone(),
                                        label: format!("AlertPolicy: {}", entity.name),
                                        category: NodeKind::Alert,
                                        risk_score: 0.0,
                                        metadata: Some(entity.metadata.clone()),
                                    });

                                    for target in &entity.alerts {
                                        let target_urn =
                                            crate::platform::urn::build_urn(NodeKind::Role, target);
                                        obs_edges.push(GraphEdge {
                                            source: target_urn,
                                            target: entity.urn.clone(),
                                            relation: EdgeKind::Owns,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }
                                }
                                "AlertCondition" => {
                                    obs_nodes.push(GraphNode {
                                        id: entity.urn.clone(),
                                        label: format!("AlertCondition: {}", entity.name),
                                        category: NodeKind::Alert,
                                        risk_score: 0.0,
                                        metadata: Some(entity.metadata.clone()),
                                    });

                                    for ap in &entity.alerts {
                                        let ap_urn =
                                            crate::platform::urn::build_urn(NodeKind::Alert, ap);
                                        obs_edges.push(GraphEdge {
                                            source: entity.urn.clone(),
                                            target: ap_urn,
                                            relation: EdgeKind::DependsOn,
                                            confidence: 1.0,
                                            provenance_id: ctx.provenance_id.to_string(),
                                        });
                                    }
                                }
                                "AlertNotificationTarget" => {
                                    obs_nodes.push(GraphNode {
                                        id: entity.urn.clone(),
                                        label: format!("NotificationTarget: {}", entity.name),
                                        category: NodeKind::Role,
                                        risk_score: 0.0,
                                        metadata: Some(entity.metadata.clone()),
                                    });
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to parse OpenSLO file {:?}: {}", path, e);
                    }
                }
            }
        }
    }
    ctx.cozo.insert_nodes(&obs_nodes)?;
    ctx.cozo.insert_edges(&obs_edges)?;

    ctx.counters.observability_nodes = obs_nodes.len();
    ctx.counters.observability_edges = obs_edges.len();
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 9 — Security (Cedar policies, orphan pruning, cross-surface links)
// ---------------------------------------------------------------------------
fn phase_security(ctx: &mut GraphLoadContext) -> Result<()> {
    let conn = ctx.storage.get_connection();

    // 9a. Collect deploy manifest file paths for cross-surface policy links
    let mut dm_stmt = conn
        .prepare("SELECT file_path FROM deploy_manifests")
        .into_diagnostic()?;
    let deploy_manifests: Vec<String> = dm_stmt
        .query_map([], |row| row.get(0))
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(dm_stmt);

    // 9b. Read Cedar Policies
    let mut policy_nodes = Vec::new();
    let mut policy_edges = Vec::new();
    let (policy_files, policies_complete) =
        read_policy_files(ctx.storage.root_path().join("policies").as_std_path());
    for (path, policies) in &policy_files {
        for (i, policy) in policies.iter().enumerate() {
            let rel_path = path.strip_prefix(ctx.storage.root_path()).unwrap_or(path);
            let rel_path_str = rel_path.to_string_lossy().replace('\\', "/");
            let urn = format!("urn:ledgerful:policy:{}:{}", path.to_string_lossy(), i);
            let label = if policy.cedar_id.is_empty() {
                format!("Policy: {} {}", policy.effect, i)
            } else {
                policy.cedar_id.clone()
            };
            policy_nodes.push(GraphNode {
                id: urn.clone(),
                label,
                category: NodeKind::Policy,
                risk_score: 0.0,
                metadata: Some(json!({
                    "effect": policy.effect,
                    "action": policy.action,
                    "raw": policy.raw,
                    "conditions": policy.conditions,
                    "annotations": policy.annotations,
                    "cedar_id": policy.cedar_id,
                    "is_template": policy.is_template,
                    "template_id": policy.template_id,
                    "source_file": rel_path_str,
                    "schema_version": "v1"
                })),
            });

            if let Some(ref tid) = policy.template_id {
                let t_urn = format!("urn:ledgerful:policy:template:{}", tid);
                policy_edges.push(GraphEdge {
                    source: urn.clone(),
                    target: t_urn,
                    relation: EdgeKind::MapsTo,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }

            if let Some(ref p) = policy.principal
                && p != "any"
                && !p.starts_with('?')
            {
                let p_urn = crate::platform::urn::build_urn(NodeKind::Principal, p);
                policy_nodes.push(GraphNode {
                    id: p_urn.clone(),
                    label: format!("Principal: {}", p),
                    category: NodeKind::Principal,
                    risk_score: 0.0,
                    metadata: Some(json!({"name": p, "schema_version": "v1"})),
                });
                policy_edges.push(GraphEdge {
                    source: urn.clone(),
                    target: p_urn,
                    relation: EdgeKind::Authorizes,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
            if let Some(ref a) = policy.action
                && a != "any"
                && !a.starts_with('?')
            {
                let a_urn = crate::platform::urn::build_urn(NodeKind::Action, a);
                policy_nodes.push(GraphNode {
                    id: a_urn.clone(),
                    label: format!("Action: {}", a),
                    category: NodeKind::Action,
                    risk_score: 0.0,
                    metadata: Some(json!({"name": a, "schema_version": "v1"})),
                });
                policy_edges.push(GraphEdge {
                    source: urn.clone(),
                    target: a_urn,
                    relation: EdgeKind::Authorizes,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
            if let Some(ref r) = policy.resource
                && r != "any"
                && !r.starts_with('?')
            {
                let r_urn = crate::platform::urn::build_urn(NodeKind::Resource, r);
                policy_nodes.push(GraphNode {
                    id: r_urn.clone(),
                    label: format!("Resource: {}", r),
                    category: NodeKind::Resource,
                    risk_score: 0.0,
                    metadata: Some(json!({"name": r, "schema_version": "v1"})),
                });
                policy_edges.push(GraphEdge {
                    source: urn.clone(),
                    target: r_urn.clone(),
                    relation: EdgeKind::Authorizes,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });

                for ds in &ctx.config.services.definitions {
                    if resource_matches_service(r, &ds.name) {
                        let svc_urn = crate::platform::urn::build_urn(NodeKind::Service, &ds.name);
                        policy_edges.push(GraphEdge {
                            source: urn.clone(),
                            target: svc_urn,
                            relation: EdgeKind::ProtectedBy,
                            confidence: 0.8,
                            provenance_id: ctx.provenance_id.to_string(),
                        });
                    }
                }
            }
        }
    }
    ctx.cozo.insert_nodes(&policy_nodes)?;
    ctx.cozo.insert_edges(&policy_edges)?;

    // 9c. Cascade pruning of Cedar child nodes (principal / action / resource).
    if policies_complete {
        prune_cedar_nodes(ctx.cozo, &policy_nodes);
    } else {
        tracing::warn!("Cedar node cleanup skipped: not every policy file could be read");
    }

    // 9d. Cross-surface security links
    let mut cross_edges = Vec::new();

    for p_node in policy_nodes
        .iter()
        .filter(|n| n.category == NodeKind::Policy)
    {
        let action = p_node
            .metadata
            .as_ref()
            .and_then(|m| m.get("action"))
            .and_then(|v| v.as_str())
            // List-form / unparseable constraints (e.g. `in [Action::…]`)
            // fall through to raw-source extraction rather than matching
            // against a garbage (method, path) split.
            .filter(|a| crate::policy::cedar::parse_cedar_action(a).is_some())
            .map(str::to_string)
            .or_else(|| {
                p_node.metadata.as_ref().and_then(|m| {
                    m.get("raw")
                        .and_then(|r| r.as_str())
                        .and_then(crate::policy::cedar::parse_action_from_policy_raw)
                        .map(|(method, path)| format!("Action::\"{method} {path}\""))
                })
            })
            .unwrap_or_default();
        if action.is_empty() {
            continue;
        }
        let mut hits: Vec<(String, String)> = Vec::new();
        for (method, path, _, _, _, _, _) in ctx.route_rows.iter() {
            if crate::policy::cedar::cedar_action_matches_route(&action, method, path) {
                hits.push((method.clone(), path.clone()));
            }
        }
        for (method, path) in crate::policy::cedar::prefer_api_endpoint_paths(&hits) {
            let endpoint_id = format!("urn:ledgerful:endpoint:{}:{}", method, path);
            cross_edges.push(GraphEdge {
                source: p_node.id.clone(),
                target: endpoint_id,
                relation: EdgeKind::ProtectedBy,
                confidence: 0.7,
                provenance_id: ctx.provenance_id.to_string(),
            });
        }
    }

    for cfg_node in ctx.config_nodes.iter() {
        if cfg_node.category == NodeKind::ConfigKey {
            let var_name = cfg_node.label.trim_start_matches("Config: ");
            for p_node in policy_nodes
                .iter()
                .filter(|n| n.category == NodeKind::Policy)
            {
                let references_var = p_node
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("conditions"))
                    .and_then(|c| c.as_array())
                    .map(|arr| {
                        arr.iter()
                            .any(|c| c.as_str().map(|s| s.contains(var_name)).unwrap_or(false))
                    })
                    .unwrap_or(false);
                if references_var {
                    cross_edges.push(GraphEdge {
                        source: p_node.id.clone(),
                        target: cfg_node.id.clone(),
                        relation: EdgeKind::Configures,
                        confidence: 0.75,
                        provenance_id: ctx.provenance_id.to_string(),
                    });
                }
            }
        }
    }

    for adr_node in ctx.adr_nodes.iter() {
        for p_node in policy_nodes
            .iter()
            .filter(|n| n.category == NodeKind::Policy)
        {
            let label_lc = adr_node.label.to_lowercase();
            let adr_is_security = label_lc.contains("security")
                || label_lc.contains("auth")
                || label_lc.contains("policy")
                || label_lc.contains("access");
            if adr_is_security {
                cross_edges.push(GraphEdge {
                    source: p_node.id.clone(),
                    target: adr_node.id.clone(),
                    relation: EdgeKind::Governs,
                    confidence: 0.6,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
        }
    }

    for dm_row in deploy_manifests.iter() {
        let dm_urn = crate::platform::urn::build_urn(NodeKind::DeploySurface, dm_row);
        for p_node in policy_nodes
            .iter()
            .filter(|n| n.category == NodeKind::Policy)
        {
            let refs_manifest = p_node
                .metadata
                .as_ref()
                .and_then(|m| m.get("raw"))
                .and_then(|r| r.as_str())
                .map(|raw| raw.contains(dm_row.as_str()))
                .unwrap_or(false);
            if refs_manifest {
                cross_edges.push(GraphEdge {
                    source: p_node.id.clone(),
                    target: dm_urn.clone(),
                    relation: EdgeKind::ProtectedBy,
                    confidence: 0.7,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
        }
    }

    ctx.cozo.insert_edges(&cross_edges)?;

    let sec_nodes = policy_nodes.len();
    let sec_edges = policy_edges.len() + cross_edges.len();
    ctx.counters.security_nodes = sec_nodes;
    ctx.counters.security_edges = sec_edges;
    ctx.counters.cross_surface_edges = cross_edges.len();
    ctx.policy_nodes = policy_nodes;
    ctx.deploy_manifests = deploy_manifests;
    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 10 — Cargo dependencies (from Cargo.lock)
// ---------------------------------------------------------------------------
fn phase_cargo_dependencies(ctx: &mut GraphLoadContext) -> Result<()> {
    let lock_path = ctx.storage.root_path().join("Cargo.lock");
    if !lock_path.exists() {
        // D8: only WARN when this is a Cargo/Rust tree (Cargo.toml present).
        let cargo_toml = ctx.storage.root_path().join("Cargo.toml");
        if !cargo_toml.exists() {
            tracing::debug!(
                "Cargo.lock not found and no Cargo.toml at repository root; skipping dependency ingestion (non-Rust tree)."
            );
            return Ok(());
        }
        tracing::warn!("Cargo.lock not found at repository root; skipping dependency ingestion.");
        return Ok(());
    }

    let content = std::fs::read_to_string(&lock_path).into_diagnostic()?;
    // Shared parse (typed + weakly-typed fallback) — util/cargo_lock (0153 L6).
    let pkgs_data = crate::util::cargo_lock::parse_cargo_lock(&content)?;

    if pkgs_data.is_empty() {
        return Ok(());
    }

    let mut nodes = Vec::new();
    let mut edges = Vec::new();

    // 1. First pass: collect all (name, version, source) triples keyed by name
    #[derive(Debug, Clone)]
    struct PkgInfo {
        version: String,
        source: Option<String>,
    }
    let mut name_to_packages: std::collections::HashMap<String, Vec<PkgInfo>> =
        std::collections::HashMap::new();
    for pkg in &pkgs_data {
        name_to_packages
            .entry(pkg.name.clone())
            .or_default()
            .push(PkgInfo {
                version: pkg.version.clone(),
                source: pkg.source.clone(),
            });
    }

    let build_pkg_urn = |name: &str, version: &str, source: Option<&str>| {
        if let Some(s) = source {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            s.hash(&mut hasher);
            format!(
                "urn:ledgerful:package:{}:{}:{:x}",
                name,
                version,
                hasher.finish()
            )
        } else {
            format!("urn:ledgerful:package:{}:{}", name, version)
        }
    };

    // 2. Second pass: create nodes and edges
    for pkg in &pkgs_data {
        let name = &pkg.name;
        let version = &pkg.version;
        let parent_source = pkg.source.as_deref();

        let urn = build_pkg_urn(name, version, parent_source);
        let mut metadata = json!({
            "name": name,
            "version": version,
            "ecosystem": "rust/cargo",
            "manifest": "Cargo.lock",
            "schema_version": "v1"
        });
        if let Some(s) = parent_source {
            metadata["source"] = json!(s);
        }

        nodes.push(GraphNode {
            id: urn.clone(),
            label: format!("{}@{}", name, version),
            category: NodeKind::Package,
            risk_score: 0.0,
            metadata: Some(metadata),
        });

        if let Some(deps) = &pkg.dependencies {
            for dep_str in deps {
                let (dep_name_owned, dep_version_opt) =
                    crate::util::cargo_lock::parse_lock_dep_string(dep_str);
                if dep_name_owned.is_empty() {
                    continue;
                }
                let dep_name = dep_name_owned.as_str();

                let dep_urn = if let Some(ref dep_version) = dep_version_opt {
                    let candidates = name_to_packages.get(dep_name);
                    // Try to find a package that matches both name and version.
                    // If multiple sources exist for same name/version, try to match parent's source.
                    let pkg = if let Some(pkgs) = candidates {
                        let version_matches: Vec<&PkgInfo> =
                            pkgs.iter().filter(|p| p.version == *dep_version).collect();
                        if version_matches.len() == 1 {
                            Some(version_matches[0])
                        } else {
                            // Multiple sources for same version: match parent source if possible.
                            version_matches
                                .iter()
                                .find(|p| match (parent_source, p.source.as_ref()) {
                                    (Some(ps), Some(cs)) => ps == cs,
                                    _ => false,
                                })
                                .copied()
                                .or(version_matches.first().copied())
                        }
                    } else {
                        None
                    };
                    build_pkg_urn(dep_name, dep_version, pkg.and_then(|p| p.source.as_deref()))
                } else {
                    // Resolve bare dependency name against collected package list.
                    let candidates = name_to_packages.get(dep_name);
                    match candidates {
                        Some(pkgs) if pkgs.len() == 1 => {
                            build_pkg_urn(dep_name, &pkgs[0].version, pkgs[0].source.as_deref())
                        }
                        Some(pkgs) if pkgs.len() > 1 => {
                            // Ambiguity: try source-matching heuristic.
                            let matched: Vec<&PkgInfo> = pkgs
                                .iter()
                                .filter(|p| match (parent_source, p.source.as_ref()) {
                                    (Some(ps), Some(cs)) => ps == cs,
                                    (None, _) => true,
                                    (Some(_), None) => false,
                                })
                                .collect();
                            if !matched.is_empty() {
                                // Fulfill Z-R1 requirement: target exactly one node even if still ambiguous.
                                // We pick the first match (likely the one appearing first in Cargo.lock).
                                build_pkg_urn(
                                    dep_name,
                                    &matched[0].version,
                                    matched[0].source.as_deref(),
                                )
                            } else {
                                // No source matches: fall back to the first available package to ensure graph connectivity.
                                build_pkg_urn(dep_name, &pkgs[0].version, pkgs[0].source.as_deref())
                            }
                        }
                        _ => {
                            tracing::warn!(
                                "Cargo.lock: dependency '{}' for '{}' not found in package list",
                                dep_name,
                                name
                            );
                            build_pkg_urn(dep_name, "0.0.0", None)
                        }
                    }
                };

                edges.push(GraphEdge {
                    source: urn.clone(),
                    target: dep_urn,
                    relation: EdgeKind::DependsOn,
                    confidence: 1.0,
                    provenance_id: ctx.provenance_id.to_string(),
                });
            }
        }
    }

    // 3. Orphan cleanup: prune `package` nodes left over from a previous
    // Cargo.lock ingestion whose (name, version[, source]) no longer appears
    // in the current lockfile. Without this, a version bump (e.g. cozo
    // 0.8.0 -> 0.8.1) leaves the old version's node behind forever since its
    // URN never collides with the new version's URN -- and because such
    // orphans typically lack a `source` value; pre-0153 KG-backed list
    // mislabeled them "local" (list is live Cargo.toml + Cargo.lock only now).
    // Compute the current run's URN set BEFORE inserting the fresh nodes so
    // the "existing nodes" query below still reflects the prior run only.
    //
    // IMPORTANT: `package`-category nodes are also created by a completely
    // separate ingestion path -- `OsvImporter::populate_kg` (src/index/advisories.rs),
    // used by `dependencies audit` -- which uses a different URN scheme
    // (`urn:ledgerful:package:{name}`, no version/source) and never sets
    // `metadata.manifest`. Those nodes would never collide with this phase's
    // current-run URN set and would look "stale" on every run, so candidates
    // are filtered down (in Rust, below) to only nodes whose
    // `metadata.manifest == "Cargo.lock"` -- i.e. nodes this phase itself
    // created. Do not widen this back to treating every `package`-category
    // node as a staleness candidate -- that previously caused OSV-imported
    // advisory package nodes to be silently deleted on the next re-index.
    let current_pkg_ids: std::collections::HashSet<String> =
        nodes.iter().map(|n| n.id.clone()).collect();

    // Query `id, metadata` directly (not the shared `query_nodes_by_category`
    // helper, which only projects `id, label` and would lose the `manifest`
    // marker needed to scope this cleanup) so the manifest check below can be
    // applied per-row before anything is treated as a staleness candidate.
    // Query `id, metadata` directly (not the shared `query_nodes_by_category`
    // helper, which only projects `id, label` and would lose the `manifest`
    // marker needed to scope this cleanup) so the manifest check below can be
    // applied per-row before anything is treated as a staleness candidate.
    let existing_pkgs = ctx
        .cozo
        .run_script("?[id, metadata] := *node{id: id, category: 'package', metadata: metadata}");

    if let Ok(existing) = existing_pkgs {
        let stale_ids: Vec<String> = existing
            .rows
            .into_iter()
            .filter_map(|row| {
                let mut iter = row.into_iter();
                let id = match iter.next() {
                    Some(cozo::DataValue::Str(s)) => s.to_string(),
                    other => {
                        debug!(?other, "cargo prune skipped non-Str package id");
                        return None;
                    }
                };
                let is_cargo_lock_sourced = match iter.next() {
                    Some(cozo::DataValue::Json(meta)) => meta
                        .get("manifest")
                        .and_then(|m| m.as_str())
                        .map(|m| m == "Cargo.lock")
                        .unwrap_or(false),
                    other => {
                        debug!(?other, "cargo prune skipped non-Json package metadata");
                        false
                    }
                };
                if !is_cargo_lock_sourced {
                    // Not created by this phase (e.g. an OSV-imported advisory
                    // package node from `OsvImporter::populate_kg`) -- never a
                    // staleness candidate here, regardless of URN overlap.
                    return None;
                }
                if current_pkg_ids.contains(&id) {
                    None
                } else {
                    Some(id)
                }
            })
            .collect();

        if !stale_ids.is_empty() {
            let pruned = stale_ids.len();
            if let Err(e) = ctx.cozo.remove_nodes_by_id(&stale_ids) {
                tracing::warn!("Cargo.lock cleanup: failed to prune stale package nodes: {e}");
            } else if let Err(e) = ctx.cozo.remove_edges_for_source(&stale_ids) {
                tracing::warn!(
                    "Cargo.lock cleanup: failed to prune edges for stale package nodes: {e}"
                );
            } else {
                tracing::info!(
                    "Cargo.lock cleanup: pruned {pruned} stale package node(s) no longer present in Cargo.lock"
                );
            }
        }
    }

    ctx.cozo.insert_nodes(&nodes)?;
    ctx.cozo.insert_edges(&edges)?;
    ctx.counters.packages_nodes = nodes.len();
    ctx.counters.dependencies_edges += edges.len();

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 11 — Test mappings (from test_mapping table)
// ---------------------------------------------------------------------------
fn phase_test_mappings(ctx: &mut GraphLoadContext) -> Result<()> {
    let conn = ctx.storage.get_connection();
    let mut tm_stmt = conn
        .prepare(
            "SELECT test_symbol_id, tested_symbol_id, confidence, mapping_kind, evidence \
             FROM test_mapping WHERE tested_symbol_id IS NOT NULL",
        )
        .into_diagnostic()?;

    let tm_rows: Vec<(i64, i64, f64, String, Option<String>)> = tm_stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(tm_stmt);

    // A test has one row per symbol it covers but is one node. It keeps the
    // greatest kind and evidence, as the store does for rows of one id.
    let mut tests: BTreeMap<String, (&SymbolRef, &str, Option<&str>)> = BTreeMap::new();
    let mut test_edges = Vec::new();

    for (test_id, tested_id, confidence, kind, evidence) in &tm_rows {
        let (Some(test), Some(tested)) = (ctx.symbols.get(test_id), ctx.symbols.get(tested_id))
        else {
            continue;
        };
        let test_urn = test.urn(NodeKind::Test);
        let tested_urn = tested.urn(NodeKind::Symbol);

        let found = (test, kind.as_str(), evidence.as_deref());
        tests
            .entry(test_urn.clone())
            .and_modify(|kept| {
                if (found.1, found.2) > (kept.1, kept.2) {
                    *kept = found;
                }
            })
            .or_insert(found);

        test_edges.push(GraphEdge {
            source: test_urn,
            target: tested_urn,
            relation: EdgeKind::Validates, // Use Validates for consistency with existing consumers
            confidence: *confidence,
            provenance_id: ctx.provenance_id.to_string(),
        });
    }

    let test_nodes: Vec<GraphNode> = tests
        .into_iter()
        .map(|(id, (test, kind, evidence))| GraphNode {
            id,
            label: test.qualified_name.clone(),
            category: NodeKind::Test,
            risk_score: 0.0,
            metadata: Some(json!({
                "schema_version": "v1",
                "file_path": test.file_path.replace('\\', "/"),
                "qualified_name": test.qualified_name,
                "mapping_kind": kind,
                "evidence": evidence
            })),
        })
        .collect();
    ctx.cozo.insert_nodes(&test_nodes)?;
    ctx.cozo.insert_edges(&test_edges)?;

    ctx.counters.test_nodes = test_nodes.len();
    ctx.counters.test_edges = test_edges.len();

    Ok(())
}

pub fn run_community_louvain(cozo: &CozoStorage) -> Result<Vec<Community>> {
    let script = "
        ?[node, comm_id] := *node{id: node}, comm_id = 0
    ";
    let res = cozo.run_script(script)?;
    let mut communities = Vec::new();
    let mut nodes_by_comm: std::collections::HashMap<i64, Vec<String>> =
        std::collections::HashMap::new();

    for row in res.rows {
        if let (
            Some(cozo::DataValue::Str(node)),
            Some(cozo::DataValue::Num(cozo::Num::Int(comm))),
        ) = (row.first(), row.get(1))
        {
            nodes_by_comm
                .entry(*comm)
                .or_default()
                .push(node.to_string());
        }
    }

    for (id, nodes) in nodes_by_comm {
        communities.push(Community {
            id: id as usize,
            size: nodes.len(),
            node_ids: nodes,
        });
    }

    Ok(communities)
}

/// Check whether a Cedar resource name (e.g. a simple string like "MyService"
/// or URN suffix) matches a service definition name.
///
/// Uses exact case-insensitive comparison on the final segment of the
/// resource name after stripping any URN prefix, avoiding substring matches
/// that produce false positives.
fn resource_matches_service(resource: &str, service_name: &str) -> bool {
    let r = resource
        .trim()
        .split(':')
        .next_back()
        .unwrap_or(resource.trim());
    r.eq_ignore_ascii_case(service_name) || r.eq_ignore_ascii_case(&service_name.replace('-', "_"))
}

type PolicyFile = (std::path::PathBuf, Vec<crate::policy::cedar::CedarPolicy>);

/// The policies of each `.cedar` file in `dir`, and whether every file could be
/// read and parsed. A missing directory has no policies.
fn read_policy_files(dir: &std::path::Path) -> (Vec<PolicyFile>, bool) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), true),
        Err(e) => {
            tracing::warn!("Failed to read policy directory {dir:?}: {e}");
            return (Vec::new(), false);
        }
    };
    let importer = crate::policy::cedar::CedarImporter::new();
    let mut files = Vec::new();
    let mut complete = true;
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(e) => {
                tracing::warn!("Failed to read an entry of {dir:?}: {e}");
                complete = false;
                continue;
            }
        };
        if path.extension().and_then(|e| e.to_str()) != Some("cedar") {
            continue;
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(e) => {
                tracing::warn!("Failed to read policy file {path:?}: {e}");
                complete = false;
                continue;
            }
        };
        match importer.try_parse(&content) {
            Ok(policies) => files.push((path, policies)),
            Err(e) => {
                tracing::warn!("Failed to parse policy file {path:?}: {e:?}");
                complete = false;
            }
        }
    }
    (files, complete)
}

/// Remove the Cedar nodes that this build did not make. `policy_nodes` holds
/// every policy of `policies/` and every principal, action and resource that
/// one of them names, so call it only when all files were read. A failed read of
/// the graph removes nothing.
fn prune_cedar_nodes(cozo: &CozoStorage, policy_nodes: &[GraphNode]) {
    let current: std::collections::HashSet<&str> =
        policy_nodes.iter().map(|n| n.id.as_str()).collect();
    for category in [
        NodeKind::Policy,
        NodeKind::Principal,
        NodeKind::Action,
        NodeKind::Resource,
    ] {
        let rows = match cozo.query_nodes_by_category(&category.to_string()) {
            Ok(res) => res.rows,
            Err(e) => {
                tracing::warn!("Cedar node cleanup: failed to read {category} nodes: {e}");
                continue;
            }
        };
        // Not `DataValue::to_string()`: it puts quotes around the id.
        let stale: Vec<String> = rows
            .iter()
            .filter_map(|row| row.first()?.get_str())
            .filter(|id| !current.contains(id))
            .map(str::to_string)
            .collect();
        match cozo.remove_nodes_by_id(&stale) {
            Ok(()) => info!(
                "Cedar node cleanup: pruned {} stale {category} nodes",
                stale.len()
            ),
            Err(e) => {
                tracing::warn!("Cedar node cleanup: failed to prune stale {category} nodes: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase_counters_default() {
        let counters = PhaseCounters::default();
        assert_eq!(counters.files, 0);
        assert_eq!(counters.symbols, 0);
        assert_eq!(counters.call_edges, 0);
        assert_eq!(counters.cross_surface_edges, 0);
    }

    #[test]
    fn test_resource_matches_service_exact() {
        assert!(resource_matches_service("MyService", "MyService"));
        assert!(resource_matches_service("MyService", "myService"));
        assert!(!resource_matches_service("MyService", "Other"));
    }

    #[test]
    fn test_resource_matches_service_urn_suffix() {
        assert!(resource_matches_service(
            "urn:ledgerful:resource:MyService",
            "MyService"
        ));
        assert!(resource_matches_service("My_Service", "My-Service"));
    }

    fn cedar_node(id: &str, category: NodeKind) -> GraphNode {
        GraphNode {
            id: id.to_string(),
            label: id.to_string(),
            category,
            risk_score: 0.0,
            metadata: None,
        }
    }

    /// The name of the first file is also part of the path of the second.
    const KEPT: &str = "urn:ledgerful:policy:C:/auth/policies/auth.cedar:0";
    const GONE: &str = "urn:ledgerful:policy:C:/auth/policies/gone.cedar:0";

    fn kept_nodes() -> Vec<GraphNode> {
        vec![
            cedar_node(KEPT, NodeKind::Policy),
            cedar_node("alice", NodeKind::Principal),
            cedar_node("read", NodeKind::Action),
        ]
    }

    /// Two policies that share the principal `alice`; each has its own action.
    fn all_nodes() -> Vec<GraphNode> {
        let mut nodes = kept_nodes();
        nodes.extend([
            cedar_node(GONE, NodeKind::Policy),
            cedar_node("write", NodeKind::Action),
            cedar_node("photo", NodeKind::Resource),
        ]);
        nodes
    }

    fn ids_after_cleanup(current: &[GraphNode]) -> Vec<String> {
        let cozo = CozoStorage::new_in_memory().expect("cozo");
        cozo.insert_nodes(&all_nodes()).expect("nodes");
        cozo.insert_nodes(&[cedar_node("src/a.rs", NodeKind::File)])
            .expect("file");
        prune_cedar_nodes(&cozo, current);
        let rows = cozo
            .run_script("?[id] := *node{id} :order id")
            .expect("ids");
        rows.rows
            .iter()
            .filter_map(|row| row.first()?.get_str())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn cedar_cleanup_keeps_the_nodes_of_this_build() {
        assert_eq!(
            ids_after_cleanup(&all_nodes()),
            ["alice", "photo", "read", "src/a.rs", KEPT, GONE, "write"]
        );
    }

    #[test]
    fn cedar_cleanup_removes_a_deleted_policy_and_its_own_children() {
        assert_eq!(
            ids_after_cleanup(&kept_nodes()),
            ["alice", "read", "src/a.rs", KEPT]
        );
    }

    #[test]
    fn cedar_cleanup_without_policies_removes_all_of_them() {
        assert_eq!(ids_after_cleanup(&[]), ["src/a.rs"]);
    }

    #[test]
    fn policy_files_that_cannot_be_read_or_parsed_make_the_list_incomplete() {
        const GOOD: &str = "permit(principal, action, resource);";
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path().join("policies");
        let read = || {
            let (files, complete) = read_policy_files(&dir);
            let count: usize = files.iter().map(|(_, policies)| policies.len()).sum();
            (count, complete)
        };
        assert_eq!(read(), (0, true), "no directory");
        std::fs::create_dir(&dir).expect("policies");
        std::fs::write(dir.join("a.cedar"), GOOD).expect("a");
        std::fs::write(dir.join("empty.cedar"), "").expect("empty");
        std::fs::write(dir.join("notes.txt"), "permit(").expect("notes");
        assert_eq!(read(), (1, true));
        std::fs::write(dir.join("b.cedar"), "permit(").expect("typo");
        assert_eq!(read(), (1, false), "a typo");
        std::fs::write(dir.join("b.cedar"), [0xff, 0xfe, 0x70]).expect("bytes");
        assert_eq!(read(), (1, false), "not UTF-8");
        std::fs::write(dir.join("b.cedar"), GOOD).expect("b");
        assert_eq!(read(), (2, true));
    }
}

#[cfg(test)]
#[allow(non_snake_case)]
mod symbol_name_tests {
    use super::*;

    fn symbol(file: &str, qualified: &str, name: &str) -> SymbolRef {
        SymbolRef {
            file_path: file.to_string(),
            qualified_name: qualified.to_string(),
            symbol_name: name.to_string(),
        }
    }

    #[test]
    fn find_symbol_urn__links_only_a_name_that_one_symbol_has() {
        let symbols = HashMap::from([
            (1, symbol("src/a.rs", "load", "load")),
            (2, symbol("src/b.rs", "load", "load")),
            (3, symbol("src/b.rs", "Store.save", "save")),
        ]);
        let save = "urn:ledgerful:symbol:src/b.rs::Store.save";
        for name in [
            "save",
            "Store.save",
            save,
            "urn:ledgerful:symbol:Store.save",
        ] {
            assert_eq!(
                find_symbol_urn(&symbols, name),
                Ok(save.to_string()),
                "{name}"
            );
        }
        assert_eq!(find_symbol_urn(&symbols, "load"), Err(2));
        assert_eq!(find_symbol_urn(&symbols, "gone"), Err(0));
    }
}

#[cfg(test)]
mod node_text_index_tests {
    use super::*;

    #[test]
    fn a_graph_build_drops_the_older_node_text_index_once() {
        let cozo = CozoStorage::new_in_memory().expect("store");
        let indices = || format!("{:?}", cozo.get_indices("node").expect("indices"));
        assert!(!indices().contains("fts_idx"), "{}", indices());
        cozo.run_script("::fts create node:fts_idx {extractor: label, tokenizer: Simple}")
            .expect("older index");
        assert!(indices().contains("fts_idx"), "{}", indices());
        drop_node_text_index(&cozo);
        assert!(!indices().contains("fts_idx"), "{}", indices());
        drop_node_text_index(&cozo);
        assert!(!indices().contains("fts_idx"), "{}", indices());
    }
}
