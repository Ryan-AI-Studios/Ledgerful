#[cfg(test)]
use crate::config::model::Config;
use crate::index::bindings::FileBinding;
use crate::index::call_graph::{
    CallEdge, CallerIndex, CallerLookupRow, FileUseCollector, INSERT_FILE_USE, Receivers, Sight,
    around_call, keeps_row, lookup_caller_id, needs_module, resolve_edge, stored_evidence,
};
use crate::index::derived_rows::{self, Built, FileRows};
use crate::index::incoming_calls;
use crate::index::module_path::derive_module_path;
use crate::index::orchestrator::{BINARY_EXTENSIONS, ProjectIndexer, SUPPORTED_EXTENSIONS};
use crate::index::resolve::{
    FileFacts, ImportIndex, Imports, Reach, ResolveCandidate, ResolveInput, RustFacts,
    build_resolve_maps, file_facts, has_method, resolve_candidate_from_row, rust_method_call,
};
use crate::index::rows::{
    FileIdAllocator, delete_file_index_dependents, get_file_id_by_path, insert_symbol_row,
    load_all_file_bindings, replace_file_bindings, upsert_file_row_allocated,
};
use crate::index::types::{ProjectFile, ProjectSymbol};
use crate::platform::urn::symbol_urn;
use crate::state::graph_kinds::{EdgeKind, NodeKind};
use crate::state::storage_cozo::{GraphEdge, GraphNode};
use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
use camino::Utf8PathBuf;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;
use serde_json::json;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use tracing::{debug, warn};

/// Maps used by incremental edge resolution and Cozo URN wiring.
struct SymbolMaps {
    by_bare: HashMap<String, Vec<ResolveCandidate>>,
    by_qualified: HashMap<String, Vec<ResolveCandidate>>,
    /// symbol_id → graph node id
    urn_by_symbol_id: HashMap<i64, String>,
    /// file_id → module path (`crate::…`)
    module_path_by_file: HashMap<i64, String>,
    /// file_id → bound_name → BindingInfo
    bindings_by_file: HashMap<i64, HashMap<String, crate::index::bindings::BindingInfo>>,
    files: FileFacts,
    imports: ImportIndex,
    rust_facts: RustFacts,
}

pub struct IncrementalSyncEngine {
    pub indexer: ProjectIndexer,
    repo_path: Utf8PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct SyncDelta {
    pub files_processed: usize,
    pub nodes_added: usize,
    pub nodes_removed: usize,
    pub edges_added: usize,
    pub edges_removed: usize,
}

/// What the SQLite half of a batch hands to the graph store.
struct SqliteDelta {
    affected: Vec<AffectedFileRecord>,
    /// `(source, target)` of the calls that other files lost.
    unlinked: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct AffectedFileRecord {
    file_path: String,
    old_qualified_names: Vec<String>,
    new_nodes: Vec<GraphNode>,
    new_edges: Vec<GraphEdge>,
}

impl IncrementalSyncEngine {
    pub fn new(indexer: ProjectIndexer, repo_path: Utf8PathBuf) -> Self {
        Self { indexer, repo_path }
    }

    pub fn process_batch(&mut self, batch: &WatchBatch) -> Result<SyncDelta> {
        let events = self.filter_and_dedup_events(batch);
        if events.is_empty() {
            return Ok(SyncDelta::default());
        }

        let stored = self.apply_sqlite_delta(&events)?;
        let delta = self.apply_cozo_delta(&stored)?;

        // 0154: diagnostic only — product surface is watch `println!` (B3).
        // Keep debug so ambient RUST_LOG=info does not dual-emit with watch.
        debug!(
            "Incremental sync: {} files, +{} nodes, -{} nodes, +{} edges, -{} edges",
            delta.files_processed,
            delta.nodes_added,
            delta.nodes_removed,
            delta.edges_added,
            delta.edges_removed,
        );

        Ok(delta)
    }

    fn filter_and_dedup_events(&self, batch: &WatchBatch) -> Vec<WatchEvent> {
        let mut seen: HashMap<Utf8PathBuf, WatchEvent> = HashMap::new();
        for event in &batch.events {
            let ext = event.path.extension().unwrap_or("");
            if !SUPPORTED_EXTENSIONS.contains(&ext) || BINARY_EXTENSIONS.contains(&ext) {
                continue;
            }
            match seen.get(&event.path) {
                Some(existing)
                    if existing.kind != WatchEventKind::Unknown
                        && event.kind == WatchEventKind::Unknown => {}
                _ => {
                    // Last meaningful event wins for the same path. Some platforms emit
                    // Unknown events after Create/Modify; those must not erase actionable work.
                    seen.insert(event.path.clone(), event.clone());
                }
            }
        }
        seen.into_values().collect()
    }

    fn normalize_relative(raw: &str) -> String {
        raw.replace('\\', "/")
    }

    fn apply_sqlite_delta(&mut self, events: &[WatchEvent]) -> Result<SqliteDelta> {
        // Collect old qualified names before any mutations (immutable borrow)
        let mut old_names_by_path: HashMap<String, Vec<String>> = HashMap::new();
        {
            let conn = self.indexer.storage().get_connection();
            for event in events {
                let relative = Self::normalize_relative(
                    event
                        .path
                        .strip_prefix(&self.repo_path)
                        .unwrap_or(&event.path)
                        .as_str(),
                );
                let names = Self::get_qualified_names_for_file(conn, &relative)?;
                old_names_by_path.insert(relative.clone(), names);
            }
        }

        // Phase 1: parse all files outside the transaction (file IO, immutable borrow)
        #[derive(Debug, Clone)]
        struct ParsedFile {
            event: WatchEvent,
            project_file: Option<ProjectFile>,
            project_symbols: Vec<ProjectSymbol>,
            calls: Vec<CallEdge>,
            bindings: Vec<FileBinding>,
            /// The text the calls came from.
            content: Option<String>,
            /// The file exists but did not parse, so its rows go with no
            /// replacement although it was not deleted.
            unparsed: bool,
            rows: Option<FileRows>,
        }

        // Over the whole changed set, before the first write.
        let changed: Vec<Utf8PathBuf> = events
            .iter()
            .filter(|event| matches!(event.kind, WatchEventKind::Create | WatchEventKind::Modify))
            .map(|event| self.repo_path.join(&event.path))
            .collect();
        let derive = derived_rows::within_limit(changed.iter().map(|path| path.as_std_path()));

        let mut parsed: Vec<ParsedFile> = Vec::new();
        for event in events {
            let relative = Self::normalize_relative(
                event
                    .path
                    .strip_prefix(&self.repo_path)
                    .unwrap_or(&event.path)
                    .as_str(),
            );

            match event.kind {
                WatchEventKind::Create | WatchEventKind::Modify => {
                    let full_path = if event.path.is_absolute() {
                        event.path.clone()
                    } else {
                        self.repo_path.join(&relative)
                    };

                    if !full_path.exists() {
                        warn!("File no longer exists, skipping: {}", full_path);
                        continue;
                    }
                    match self.indexer.index_file_with_edges(&full_path) {
                        Ok(indexed) => {
                            if indexed.project_file.parse_status == "PARSE_FAILED" {
                                warn!("Skipping parse-failed file: {}", event.path);
                                // Even if parse fails, we process it by leaving it in the affected list
                                // as a deletion of its previous symbols to avoid leaving stale knowledge graph nodes.
                                parsed.push(ParsedFile {
                                    event: WatchEvent {
                                        path: event.path.clone(),
                                        kind: WatchEventKind::Delete,
                                    },
                                    project_file: None,
                                    project_symbols: Vec::new(),
                                    calls: Vec::new(),
                                    bindings: Vec::new(),
                                    content: None,
                                    unparsed: true,
                                    rows: None,
                                });
                                continue;
                            }
                            // The rows must come from the text that was indexed.
                            let project_file = &indexed.project_file;
                            let rows = indexed
                                .content
                                .as_deref()
                                .filter(|content| {
                                    derive
                                        && project_file.content_hash.as_deref()
                                            == Some(
                                                blake3::hash(content.as_bytes()).to_hex().as_str(),
                                            )
                                })
                                .map(|content| {
                                    derived_rows::derive_file_rows(
                                        &project_file.file_path,
                                        project_file.language.as_deref(),
                                        Some(content),
                                        &indexed.project_symbols,
                                    )
                                });
                            parsed.push(ParsedFile {
                                event: event.clone(),
                                project_file: Some(indexed.project_file),
                                project_symbols: indexed.project_symbols,
                                calls: indexed.calls,
                                bindings: indexed.bindings,
                                content: indexed.content,
                                unparsed: false,
                                rows,
                            });
                        }
                        Err(e) => {
                            warn!("Parse failure for {}: {}", event.path, e);
                            // Treat as deletion if we can't parse it at all
                            parsed.push(ParsedFile {
                                event: WatchEvent {
                                    path: event.path.clone(),
                                    kind: WatchEventKind::Delete,
                                },
                                project_file: None,
                                project_symbols: Vec::new(),
                                calls: Vec::new(),
                                bindings: Vec::new(),
                                content: None,
                                unparsed: true,
                                rows: None,
                            });
                            continue;
                        }
                    }
                }
                WatchEventKind::Delete => {
                    parsed.push(ParsedFile {
                        event: event.clone(),
                        project_file: None,
                        project_symbols: Vec::new(),
                        calls: Vec::new(),
                        bindings: Vec::new(),
                        content: None,
                        unparsed: false,
                        rows: None,
                    });
                }
                _ => {}
            }
        }

        let fits =
            derived_rows::within_row_limit(parsed.iter().filter_map(|item| item.rows.as_ref()));

        // Phase 2: SQLite mutations within the transaction (mutable borrow)
        let conn = self.indexer.storage_mut().get_connection_mut();
        // 0620 (D7): `IMMEDIATE`, so the id floor read below holds until commit.
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .into_diagnostic()?;
        let mut alloc = FileIdAllocator::begin(&tx)?;

        let paths: Vec<String> = parsed
            .iter()
            .map(|item| {
                Self::normalize_relative(
                    item.event
                        .path
                        .strip_prefix(&self.repo_path)
                        .unwrap_or(&item.event.path)
                        .as_str(),
                )
            })
            .collect();
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let before = derived_rows::before_delete(&tx, &path_refs)?;
        let incoming = incoming_calls::let_go(&tx, &path_refs)?;
        let incoming_uses = incoming_calls::let_go_uses(&tx, &path_refs)?;
        let mut derived: Vec<(i64, String, &FileRows)> = Vec::new();

        let mut affected: Vec<AffectedFileRecord> = Vec::new();
        for item in &parsed {
            let relative = Self::normalize_relative(
                item.event
                    .path
                    .strip_prefix(&self.repo_path)
                    .unwrap_or(&item.event.path)
                    .as_str(),
            );
            let old_qualified_names = old_names_by_path
                .get(&relative)
                .cloned()
                .unwrap_or_default();

            match item.event.kind {
                WatchEventKind::Create | WatchEventKind::Modify => {
                    let Some(project_file) = item.project_file.as_ref() else {
                        tracing::warn!(
                            path = %relative,
                            "incremental watch event missing parsed project_file; skipping"
                        );
                        continue;
                    };
                    // Delete old dependents and symbols
                    delete_file_index_dependents(&tx, &relative)?;
                    tx.execute(
                        "DELETE FROM project_symbols WHERE file_id IN \
                         (SELECT id FROM project_files WHERE file_path = ?1)",
                        [&relative],
                    )
                    .into_diagnostic()?;

                    // Upsert file row (new records take an allocator id)
                    let file_id = upsert_file_row_allocated(&tx, &mut alloc, project_file)?;

                    // Insert new symbols and bindings
                    for ps in &item.project_symbols {
                        insert_symbol_row(&tx, ps, file_id)?;
                    }
                    replace_file_bindings(&tx, file_id, &item.bindings)?;
                    if let Some(rows) = item.rows.as_ref() {
                        derived.push((file_id, relative.clone(), rows));
                    }

                    affected.push(AffectedFileRecord {
                        file_path: relative.clone(),
                        old_qualified_names,
                        new_nodes: Self::build_nodes(
                            &relative,
                            project_file,
                            &item.project_symbols,
                        ),
                        new_edges: Vec::new(), // populated later after all symbols are in
                    });
                }
                WatchEventKind::Delete => {
                    delete_file_index_dependents(&tx, &relative)?;
                    tx.execute(
                        "UPDATE project_files SET parse_status = 'DELETED' WHERE file_path = ?1",
                        [&relative],
                    )
                    .into_diagnostic()?;
                    tx.execute(
                        "DELETE FROM project_symbols WHERE file_id IN \
                         (SELECT id FROM project_files WHERE file_path = ?1)",
                        [&relative],
                    )
                    .into_diagnostic()?;

                    affected.push(AffectedFileRecord {
                        file_path: relative.clone(),
                        old_qualified_names,
                        new_nodes: Vec::new(),
                        new_edges: Vec::new(),
                    });
                }
                _ => {}
            }
        }

        let batch: Vec<(i64, &str, &FileRows)> = derived
            .iter()
            .map(|(file_id, path, rows)| (*file_id, path.as_str(), *rows))
            .collect();
        let mut built = if fits {
            derived_rows::write_rows(&tx, &batch)?
        } else {
            Built::NOT_BUILT
        };
        if parsed
            .iter()
            .any(|item| item.unparsed || (item.project_file.is_some() && item.rows.is_none()))
        {
            built = Built::NOT_BUILT;
        }
        let names = parsed
            .iter()
            .flat_map(|item| &item.project_symbols)
            .map(|ps| ps.symbol_name.as_str());
        derived_rows::restore(&tx, &before, built, names)?;
        crate::index::route_prefixes::compose(&tx)?;
        let unlinked = incoming_calls::relink(&tx, &incoming)?;
        incoming_calls::relink_uses(&tx, &incoming_uses)?;

        // Phase 3: Build symbol resolution maps from the current DB state
        let symbol_maps = Self::build_symbol_maps(&tx, self.repo_path.as_std_path())?;

        // Phase 4: Resolve calls and insert structural edges, then build GraphEdges
        for item in &parsed {
            let relative = Self::normalize_relative(
                item.event
                    .path
                    .strip_prefix(&self.repo_path)
                    .unwrap_or(&item.event.path)
                    .as_str(),
            );

            if item.event.kind == WatchEventKind::Delete {
                continue;
            }

            let file_id = match get_file_id_by_path(&tx, &relative) {
                Ok(id) => id,
                Err(_) => continue,
            };

            // Get caller symbols in this file
            let mut caller_stmt = tx
                .prepare(
                    "SELECT id, symbol_name, qualified_name, symbol_kind, byte_start, byte_end \
                     FROM project_symbols WHERE file_id = ?1",
                )
                .into_diagnostic()?;
            let caller_rows = caller_stmt
                .query_map([file_id], |row| {
                    Ok(CallerLookupRow {
                        id: row.get(0)?,
                        symbol_name: row.get(1)?,
                        qualified_name: row.get(2)?,
                        symbol_kind: row.get(3)?,
                        span: row.get::<_, Option<i64>>(4)?.zip(row.get(5)?),
                    })
                })
                .into_diagnostic()?;
            let mut caller_lookup = Vec::new();
            for row in caller_rows {
                caller_lookup.push(row.into_diagnostic()?);
            }
            drop(caller_stmt);

            let Some(record) = affected.iter_mut().find(|r| r.file_path == relative) else {
                tracing::warn!(
                    path = %relative,
                    "incremental call edge pass missing affected record; skipping file"
                );
                continue;
            };

            let written = OnceCell::new();
            let nesting = OnceCell::new();
            let all_written = || {
                written
                    .get_or_init(|| {
                        item.project_symbols
                            .iter()
                            .map(CallerLookupRow::written)
                            .collect::<Vec<_>>()
                    })
                    .as_slice()
            };
            let callers = CallerIndex::new(&caller_lookup);
            let mut linked = HashSet::new();
            let content = item.content.as_deref().unwrap_or("");
            let sight = Sight::new(std::path::Path::new(&relative), content, &caller_lookup);
            let mut uses = FileUseCollector::new(file_id, &relative, content);
            let receivers = Receivers::new(&relative, content);
            for call in &item.calls {
                let caller = lookup_caller_id(&call.caller_name, call.at, &callers, all_written);
                if caller.is_none() && !uses.takes(call) {
                    continue;
                }

                let empty_bindings = HashMap::new();
                let caller_bindings = symbol_maps
                    .bindings_by_file
                    .get(&file_id)
                    .unwrap_or(&empty_bindings);
                let caller_module = symbol_maps.module_path_by_file.get(&file_id);
                let inline = needs_module(call, caller_bindings);
                let around = around_call(&callers, call.at, inline, &nesting, all_written);
                let (receiver, hidden) = receivers.of(call);
                let given = receivers.of_plain(call);
                let (class_from, shadowed) = receivers.of_class(call);
                let made = receivers.made(call, |method| has_method(&symbol_maps.by_bare, method));
                let mut reach = Reach::of(&symbol_maps.rust_facts, call, &around);
                reach.receiver = &receiver;
                reach.hidden = hidden;
                reach.given = &given;
                reach.class_from = &class_from;
                reach.hidden.class |= shadowed;
                reach.hidden.declared =
                    receivers.declares(call, |row| caller_bindings.contains_key(row));
                reach.made = made.as_ref();
                let object = receivers.object(call);
                reach.object = object.as_ref();
                if sight.hides(&call.callee_name, call.at, all_written) {
                    reach.unseen = Some(&call.callee_name);
                }
                let input = ResolveInput {
                    callee_name: &call.callee_name,
                    caller_file_id: file_id,
                    candidates_by_bare_name: &symbol_maps.by_bare,
                    candidates_by_qualified: &symbol_maps.by_qualified,
                    caller_module_path: caller_module.map(String::as_str),
                    caller_bindings,
                    module_path_by_file: &symbol_maps.module_path_by_file,
                    rust_method_call: rust_method_call(call, file_id, &symbol_maps.files),
                    files: &symbol_maps.files,
                    imports: Some(Imports {
                        index: &symbol_maps.imports,
                        bindings: &symbol_maps.bindings_by_file,
                    }),
                    reach: Some(reach),
                };
                let Some(caller_symbol_id) = caller else {
                    uses.add(call, input, &caller_lookup);
                    continue;
                };
                let caller_urn = symbol_maps
                    .urn_by_symbol_id
                    .get(&caller_symbol_id)
                    .cloned()
                    .unwrap_or_else(|| symbol_urn(NodeKind::Symbol, &relative, &call.caller_name));
                for resolved in resolve_edge(call, input).each() {
                    if !keeps_row(call, caller_symbol_id, &resolved, &mut linked) {
                        continue;
                    }
                    let resolution_status = resolved.status.as_str();
                    let kind = call.row_kind(resolved.callee_symbol_id.is_some());
                    let confidence = if kind == call.call_kind {
                        call.confidence
                    } else {
                        kind.default_confidence()
                    };

                    tx.execute(
                        "INSERT INTO structural_edges \
                         (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, \
                          unresolved_callee, call_kind, resolution_status, confidence, evidence) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        rusqlite::params![
                            caller_symbol_id,
                            file_id,
                            resolved.callee_symbol_id,
                            resolved.callee_file_id,
                            resolved.unresolved_callee,
                            kind.as_str(),
                            resolution_status,
                            confidence,
                            stored_evidence(&call.evidence),
                        ],
                    )
                    .into_diagnostic()?;

                    if resolution_status == "RESOLVED"
                        && let Some(callee_id) = resolved.callee_symbol_id
                        && let Some(target) = symbol_maps.urn_by_symbol_id.get(&callee_id)
                    {
                        record.new_edges.push(GraphEdge {
                            source: caller_urn.clone(),
                            target: target.clone(),
                            relation: EdgeKind::Calls,
                            confidence,
                            provenance_id: "incremental_sync".to_string(),
                        });
                    }
                }
            }
            // No graph store edge: there is no caller node.
            for used in uses.into_rows() {
                tx.execute(
                    INSERT_FILE_USE,
                    rusqlite::params![
                        used.file_id,
                        used.callee_symbol_id,
                        used.is_call,
                        used.line,
                        used.evidence,
                    ],
                )
                .into_diagnostic()?;
            }
        }

        tx.commit().into_diagnostic()?;
        Ok(SqliteDelta { affected, unlinked })
    }

    fn apply_cozo_delta(&self, stored: &SqliteDelta) -> Result<SyncDelta> {
        let affected = &stored.affected;
        let Some(cozo) = self.indexer.cozo() else {
            let files_processed = affected.len();
            return Ok(SyncDelta {
                files_processed,
                ..SyncDelta::default()
            });
        };

        let mut nodes_to_remove: Vec<String> = Vec::new();
        let mut edges_to_remove_sources: Vec<String> = Vec::new();
        let mut nodes_to_add: Vec<GraphNode> = Vec::new();
        let mut edges_to_add: Vec<GraphEdge> = Vec::new();
        let mut gone_symbols: Vec<String> = Vec::new();
        let mut gone_tests: Vec<String> = Vec::new();

        for record in affected {
            // Old nodes: file path + old qualified names (MUST use URNs for deletion)
            nodes_to_remove.push(crate::platform::urn::build_urn(
                NodeKind::File,
                &record.file_path,
            ));
            let kept: HashSet<&str> = record.new_nodes.iter().map(|n| n.id.as_str()).collect();
            for qn in &record.old_qualified_names {
                let urn = symbol_urn(NodeKind::Symbol, &record.file_path, qn);
                // Calls from other files stay while their target does.
                if !kept.contains(urn.as_str()) {
                    gone_symbols.push(urn.clone());
                    gone_tests.push(symbol_urn(NodeKind::Test, &record.file_path, qn));
                }
                nodes_to_remove.push(urn.clone());
                edges_to_remove_sources.push(urn);
            }

            // New nodes and edges
            nodes_to_add.extend(record.new_nodes.clone());
            edges_to_add.extend(record.new_edges.clone());
        }

        let nodes_removed = nodes_to_remove.len();
        let edges_removed = edges_to_remove_sources.len();
        let nodes_added = nodes_to_add.len();
        let edges_added = edges_to_add.len();

        cozo.remove_nodes_by_id(&nodes_to_remove)?;
        cozo.remove_edges_for_source(&edges_to_remove_sources)?;
        cozo.remove_nodes_by_id(&gone_tests)?;
        cozo.remove_edges_for_source(&gone_tests)?;
        cozo.remove_edges_for_target(&gone_symbols)?;
        // The node can be kept while a call no longer means it.
        cozo.remove_edges(&stored.unlinked, EdgeKind::Calls)?;

        // H2: Prune stale snippet embeddings for all affected file paths so the
        // vector store stays consistent after re-indexing.
        let affected_paths: Vec<String> = affected.iter().map(|r| r.file_path.clone()).collect();
        if let Err(e) = cozo.remove_snippets_for_files(&affected_paths) {
            warn!("Failed to prune stale snippet embeddings: {e}");
        }

        cozo.put_node_batch(&nodes_to_add)?;
        cozo.put_edge_batch(&edges_to_add)?;

        Ok(SyncDelta {
            files_processed: affected.len(),
            nodes_added,
            nodes_removed,
            edges_added,
            edges_removed,
        })
    }

    fn get_qualified_names_for_file(conn: &Connection, file_path: &str) -> Result<Vec<String>> {
        let mut stmt = conn
            .prepare(
                "SELECT ps.qualified_name FROM project_symbols ps \
                 JOIN project_files pf ON ps.file_id = pf.id \
                 WHERE pf.file_path = ?1",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([file_path], |row| row.get::<_, String>(0))
            .into_diagnostic()?;
        let mut names = Vec::new();
        for row in rows {
            names.push(row.into_diagnostic()?);
        }
        Ok(names)
    }

    fn build_symbol_maps(conn: &Connection, repo_path: &std::path::Path) -> Result<SymbolMaps> {
        let mut stmt = conn
            .prepare(
                "SELECT id, file_id, symbol_name, qualified_name, symbol_kind, metadata \
                 FROM project_symbols",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })
            .into_diagnostic()?;

        let mut candidates = Vec::new();
        let mut symbols: Vec<(i64, i64, String)> = Vec::new();

        let mut declared: Vec<(i64, i64, String, String)> = Vec::new();

        for row in rows {
            let (sym_id, fid, name, qualified, kind, metadata) = row.into_diagnostic()?;
            if let Some(metadata) = metadata {
                declared.push((sym_id, fid, name.clone(), metadata));
            }
            symbols.push((sym_id, fid, qualified.clone()));
            candidates.push(resolve_candidate_from_row(
                sym_id, fid, name, qualified, kind,
            ));
        }

        let (by_bare, by_qualified) = build_resolve_maps(candidates);

        // Module paths from project_files
        let mut file_stmt = conn
            .prepare(
                "SELECT id, file_path, COALESCE(parse_status, '') = 'DELETED' FROM project_files",
            )
            .into_diagnostic()?;
        let file_rows = file_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            })
            .into_diagnostic()?;
        let mut module_path_by_file = HashMap::new();
        let mut file_paths = Vec::new();
        let mut gone = HashSet::new();
        for row in file_rows {
            let (fid, path, deleted) = row.into_diagnostic()?;
            if deleted {
                gone.insert(fid);
            }
            if let Some(mp) = derive_module_path(&path, None) {
                module_path_by_file.insert(fid, mp);
            }
            file_paths.push((fid, path));
        }
        drop(file_stmt);
        let files = file_facts(file_paths.iter().map(|(id, path)| (*id, path.as_str())));

        let path_by_file: HashMap<i64, &str> = file_paths
            .iter()
            .map(|(id, path)| (*id, path.as_str()))
            .collect();
        let urn_by_symbol_id = symbols
            .iter()
            .filter_map(|(id, fid, qualified)| {
                let path = path_by_file.get(fid)?;
                Some((*id, symbol_urn(NodeKind::Symbol, path, qualified)))
            })
            .collect();

        let bindings_by_file = load_all_file_bindings(conn)?;
        // As in the call graph builder: no import means a file that is gone.
        let mut imports = ImportIndex::new(
            repo_path,
            file_paths
                .iter()
                .filter(|(id, _)| !gone.contains(id))
                .map(|(id, path)| (*id, path.as_str())),
        );

        imports.read_java(
            declared
                .iter()
                .map(|(id, _, _, metadata)| (*id, Some(metadata.as_str()))),
        );
        imports.read_go(
            declared
                .iter()
                .map(|(id, _, _, metadata)| (*id, Some(metadata.as_str()))),
        );
        let rust_facts = RustFacts::new(
            &imports,
            declared.iter().map(|(id, fid, name, metadata)| {
                (*id, *fid, name.as_str(), Some(metadata.as_str()))
            }),
        );

        Ok(SymbolMaps {
            by_bare,
            by_qualified,
            urn_by_symbol_id,
            module_path_by_file,
            bindings_by_file,
            files,
            imports,
            rust_facts,
        })
    }

    fn build_nodes(
        file_path: &str,
        project_file: &ProjectFile,
        project_symbols: &[ProjectSymbol],
    ) -> Vec<GraphNode> {
        let mut nodes = Vec::new();
        nodes.push(GraphNode {
            id: crate::platform::urn::build_urn(NodeKind::File, file_path),
            label: file_path.to_string(),
            category: NodeKind::File,
            risk_score: 0.0,
            metadata: Some(json!({ "language": project_file.language, "schema_version": "v1" })),
        });
        for ps in project_symbols {
            nodes.push(crate::index::graph_loader::symbol_node(
                file_path,
                &ps.qualified_name,
                &ps.symbol_name,
                &ps.symbol_kind,
            ));
        }
        nodes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::call_graph::CallGraphBuilder;
    use crate::state::migrations::get_migrations;
    use crate::state::storage::StorageManager;
    use crate::state::storage_cozo::CozoStorage;
    use camino::Utf8PathBuf;
    use rusqlite::Connection;
    use std::collections::BTreeMap;
    use std::io::Write;

    fn in_memory_storage_with_cozo() -> StorageManager {
        let conn = Connection::open_in_memory().unwrap();
        let mut conn = conn;
        get_migrations().to_latest(&mut conn).unwrap();
        let mut storage = StorageManager::init_from_conn(conn);
        let cozo = CozoStorage::new(&std::path::PathBuf::from("")).unwrap();
        storage.set_cozo(Some(cozo));
        storage
    }

    fn in_memory_storage_without_cozo() -> StorageManager {
        let conn = Connection::open_in_memory().unwrap();
        let mut conn = conn;
        get_migrations().to_latest(&mut conn).unwrap();
        StorageManager::init_from_conn(conn)
    }

    fn temp_repo_with_file(file_name: &str, content: &str) -> (tempfile::TempDir, Utf8PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo_path = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let src_dir = repo_path.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let file_path = src_dir.join(file_name);
        let mut file = std::fs::File::create(&file_path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        (dir, repo_path)
    }

    /// 0724: watch puts the derived rows of its files back.
    #[test]
    fn process_batch_writes_the_derived_rows_of_its_files() {
        let (_dir, repo_path) = temp_repo_with_file(
            "lib.rs",
            "pub fn load() {\n    let _ = std::env::var(\"APP_TOKEN\");\n    tracing::error!(\"x\");\n}\n\
             pub fn app() -> Router {\n    Router::new().route(\"/x\", get(load))\n}\n",
        );
        let indexer = ProjectIndexer::new(
            in_memory_storage_without_cozo(),
            repo_path.clone(),
            Config::default(),
        );
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());
        let event = |kind| {
            WatchBatch::new(vec![WatchEvent {
                path: repo_path.join("src/lib.rs"),
                kind,
            }])
        };
        let count = |engine: &IncrementalSyncEngine, sql: &str| -> i64 {
            engine
                .indexer
                .storage()
                .get_connection()
                .query_row(sql, [], |row| row.get(0))
                .unwrap()
        };
        const ENV: &str = "SELECT COUNT(*) FROM env_references";
        const LOGS: &str = "SELECT COUNT(*) FROM observability_patterns";
        const MARKS: &str =
            "SELECT COUNT(*) FROM index_metadata WHERE key LIKE 'derived_rows_missing:%'";

        engine
            .process_batch(&event(WatchEventKind::Create))
            .unwrap();
        assert_eq!(count(&engine, ENV), 1);
        assert!(count(&engine, LOGS) >= 1);
        const ROUTES: &str = "SELECT COUNT(*) FROM api_routes WHERE handler_symbol_id IS NOT NULL";
        assert_eq!(count(&engine, ROUTES), 1);
        assert_eq!(count(&engine, MARKS), 0);

        std::fs::remove_file(repo_path.join("src/lib.rs")).unwrap();
        engine
            .process_batch(&event(WatchEventKind::Delete))
            .unwrap();
        assert_eq!(count(&engine, ENV), 0);
        assert_eq!(count(&engine, LOGS), 0);
        assert_eq!(count(&engine, MARKS), 0);
    }

    #[test]
    fn test_process_batch_modify_one_file() {
        let storage = in_memory_storage_with_cozo();
        let (_dir, repo_path) = temp_repo_with_file(
            "lib.rs",
            r#"
pub fn helper() {}
pub fn main() { helper(); }
"#,
        );

        let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());

        // Pre-seed with an old version of the file
        let conn = engine.indexer.storage().get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, parse_status, last_indexed_at) \
             VALUES ('src/lib.rs', 'Rust', 'OK', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
             VALUES (?1, 'old::helper', 'helper', 'Function', '2026-01-01T00:00:00Z')",
            [file_id],
        )
        .unwrap();
        let _ = conn;

        let batch = WatchBatch::new(vec![WatchEvent {
            path: repo_path.join("src/lib.rs"),
            kind: WatchEventKind::Modify,
        }]);

        let delta = engine.process_batch(&batch).unwrap();
        assert_eq!(delta.files_processed, 1);
        assert!(delta.nodes_added >= 2); // file + at least one symbol
        assert_eq!(delta.nodes_removed, 2); // old file node + old helper node
        assert_eq!(delta.edges_added, 1); // main -> helper

        let cozo = engine.indexer.cozo().unwrap();
        let res = cozo
            .run_script("?[id] := *node{id: id}, id = 'urn:ledgerful:file:src/lib.rs'")
            .unwrap();
        assert_eq!(res.rows.len(), 1);
    }

    /// 0799: scripts of a page share a function until its file is a module; the
    /// link from a file outside the batch then goes, as in a full build.
    #[test]
    fn a_shared_function_is_let_go_when_its_script_becomes_a_module() {
        let (_dir, repo_path) = temp_repo_with_file("shared.js", "function load() {}\n");
        std::fs::write(
            repo_path.join("src/page.js"),
            "function run() { load(); }\n",
        )
        .unwrap();
        let indexer = ProjectIndexer::new(
            in_memory_storage_without_cozo(),
            repo_path.clone(),
            Config::default(),
        );
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());
        let batch = |names: &[&str], kind: WatchEventKind| {
            WatchBatch::new(
                names
                    .iter()
                    .map(|name| WatchEvent {
                        path: repo_path.join("src").join(name),
                        kind: kind.clone(),
                    })
                    .collect(),
            )
        };
        let status = |engine: &IncrementalSyncEngine| -> String {
            engine
                .indexer
                .storage()
                .get_connection()
                .query_row(
                    "SELECT resolution_status FROM structural_edges",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };

        engine
            .process_batch(&batch(&["shared.js", "page.js"], WatchEventKind::Create))
            .unwrap();
        assert_eq!(status(&engine), "RESOLVED");

        std::fs::write(
            repo_path.join("src/shared.js"),
            "export function load() {}\n",
        )
        .unwrap();
        engine
            .process_batch(&batch(&["shared.js"], WatchEventKind::Modify))
            .unwrap();
        assert_eq!(status(&engine), "UNRESOLVED");
    }

    #[test]
    fn test_process_batch_java_constructor_callers_keep_distinct_init_edges() {
        let storage = in_memory_storage_with_cozo();
        let (_dir, repo_path) = temp_repo_with_file(
            "Pair.java",
            r#"
package com.example;
class A { A() { aOnly(); } void aOnly() {} }
class B { B() { bOnly(); } void bOnly() {} }
"#,
        );

        let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());

        let conn = engine.indexer.storage().get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, parse_status, last_indexed_at) \
             VALUES ('src/Pair.java', 'Java', 'OK', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
             VALUES (?1, 'old.A', 'A', 'Class', '2026-01-01T00:00:00Z')",
            [file_id],
        )
        .unwrap();
        let _ = conn;

        let batch = WatchBatch::new(vec![WatchEvent {
            path: repo_path.join("src/Pair.java"),
            kind: WatchEventKind::Modify,
        }]);
        let delta = engine.process_batch(&batch).unwrap();
        assert!(
            delta.edges_added >= 2,
            "both resolved constructor calls must reach Cozo; delta={delta:?}"
        );

        let conn = engine.indexer.storage().get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT caller.qualified_name \
                 FROM structural_edges se \
                 JOIN project_symbols caller ON se.caller_symbol_id = caller.id",
            )
            .unwrap();
        let callers: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        drop(stmt);
        assert!(
            callers.iter().any(|name| name == "com.example.A.<init>"),
            "sqlite caller A.<init>; callers={callers:?}"
        );
        assert!(
            callers.iter().any(|name| name == "com.example.B.<init>"),
            "sqlite caller B.<init>; callers={callers:?}"
        );

        let cozo = engine.indexer.cozo().unwrap();
        let res = cozo
            .run_script("?[source, target, relation] := *edge{source, target, relation}")
            .unwrap();
        let sources: Vec<String> = res
            .rows
            .iter()
            .filter_map(|row| match row.first() {
                Some(cozo::DataValue::Str(source)) => Some(source.to_string()),
                _ => None,
            })
            .collect();
        assert!(
            sources
                .iter()
                .any(|source| source == "urn:ledgerful:symbol:src/Pair.java::com.example.A.<init>"),
            "cozo source A.<init>; sources={sources:?}"
        );
        assert!(
            sources
                .iter()
                .any(|source| source == "urn:ledgerful:symbol:src/Pair.java::com.example.B.<init>"),
            "cozo source B.<init>; sources={sources:?}"
        );
    }

    /// 0784: a call belongs to the function it stands in, also when others of
    /// the file have the same name, for `watch` and for a build.
    #[test]
    fn a_call_belongs_to_the_function_it_stands_in() {
        // File, content, and the caller of each callee.
        type Case = (&'static str, &'static str, Calls);
        let cases: [Case; 14] = [
            (
                "a.rs",
                "struct A;\nstruct B;\n\
                 impl A { fn run(&self) { a_run(); fn inner() { a_inner() } } }\n\
                 trait T { fn run(&self) { t_run() } }\n\
                 impl T for B { fn run(&self) { b_run() } }\n\
                 fn run() { free_run() }\nfn inner() { free_inner() }\n\
                 impl From<u8> for A { fn from(_: u8) -> A { from_u8() } }\n\
                 impl From<u16> for A { fn from(_: u16) -> A { from_u16() } }\n\
                 impl From<u8> for B { fn from(_: u8) -> B { from_b() } }\n\
                 fn outer() { fn only() { only_here() } only(); }\n",
                &[
                    ("a_run", "A.run Function"),
                    ("a_inner", "A::run::inner Function"),
                    ("t_run", "T.run Method"),
                    ("b_run", "B.run Function"),
                    ("free_run", "run Function"),
                    ("free_inner", "inner Function"),
                    ("from_u8", "A.from Function"),
                    ("from_u16", "A.from Function"),
                    ("from_b", "B.from Function"),
                    ("only_here", "only Function"),
                ],
            ),
            (
                "a.py",
                "class A:\n    def run(self):\n        a_run()\n        def inner():\n            a_inner()\n\
                 class B:\n    def run(self):\n        b_run()\n\
                 def run():\n    free_run()\ndef inner():\n    free_inner()\n\
                 def wrap():\n    def only():\n        only_here()\n    return only\n",
                &[
                    ("a_run", "A.run Method"),
                    ("a_inner", "A::run::inner Function"),
                    ("b_run", "B.run Method"),
                    ("free_run", "run Function"),
                    ("free_inner", "inner Function"),
                    ("only_here", "only Function"),
                ],
            ),
            ("a.js", SCRIPT, SCRIPT_CALLERS),
            ("a.tsx", COMPONENTS, COMPONENT_CALLERS),
            ("a.jsx", COMPONENTS, COMPONENT_CALLERS),
            ("b.js", COMPONENTS, COMPONENT_CALLERS),
            ("a.ts", SCRIPT, SCRIPT_CALLERS),
            ("a.mjs", SCRIPT, SCRIPT_CALLERS),
            ("b.cjs", COMPONENTS, COMPONENT_CALLERS),
            ("a.mts", SCRIPT, SCRIPT_CALLERS),
            ("a.cts", SCRIPT, SCRIPT_CALLERS),
            (
                "a.go",
                "package a\ntype A struct{}\ntype B struct{}\n\
                 func (a A) Run() { a_run() }\nfunc (b *B) Run() { b_run() }\n\
                 func Run() { free_run(); _ = func() { literal() } }\n",
                &[
                    ("a_run", "A.Run Method"),
                    ("b_run", "B.Run Method"),
                    ("free_run", "Run Function"),
                    ("literal", "Run Function"),
                ],
            ),
            (
                "a.cpp",
                "struct A { void run() { a_run(); } A() { a_ctor(); } };\n\
                 struct B { void run(); void run(int x) { b_run_int(); } };\n\
                 void B::run() { b_run(); }\nvoid run() { free_run(); }\n\
                 namespace n { void run() { n_run(); } }\n\
                 class C { public: C() { c_first(); } C(int x) { c_second(); } };\n\
                 struct S { S() { s_first(); } S(const S&); };\n\
                 void lam() { auto f = [] { in_lambda(); }; }\n",
                &[
                    ("a_run", "A.run Method"),
                    ("a_ctor", "A.A Method"),
                    ("b_run_int", "B.run Method"),
                    ("b_run", "B.run Method"),
                    ("free_run", "run Function"),
                    ("n_run", "run Function"),
                    ("c_first", "C.C Method"),
                    ("c_second", "C.C Method"),
                    ("s_first", "S.S Method"),
                    ("in_lambda", "lam Function"),
                ],
            ),
            (
                "A.java",
                "package p;\nclass A { void run() { a_run(); } A() { a_ctor(); } A(int x) { a_ctor2(); } }\n\
                 class B { void run() { b_run(); } class In { void run() { in_run(); } } }\n",
                &[
                    ("a_run", "p.A.run Method"),
                    ("a_ctor", "p.A.<init> Method"),
                    ("a_ctor2", "p.A.<init> Method"),
                    ("b_run", "p.B.run Method"),
                    ("in_run", "p.B.In.run Method"),
                ],
            ),
        ];
        for (file, content, expected) in cases {
            let (_dir, repo_path) = temp_repo_with_file(file, content);
            let indexer = ProjectIndexer::new(
                in_memory_storage_without_cozo(),
                repo_path.clone(),
                Config::default(),
            );
            let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());
            engine
                .process_batch(&WatchBatch::new(vec![WatchEvent {
                    path: repo_path.join("src").join(file),
                    kind: WatchEventKind::Create,
                }]))
                .unwrap();
            let expected: BTreeMap<String, String> = expected
                .iter()
                .map(|(callee, caller)| (callee.to_string(), caller.to_string()))
                .collect();
            let storage = engine.indexer.storage();
            assert_eq!(callers(storage.get_connection()), expected, "watch: {file}");
            CallGraphBuilder::new(storage, repo_path.clone().into_std_path_buf())
                .build()
                .unwrap();
            assert_eq!(callers(storage.get_connection()), expected, "build: {file}");
        }
    }

    const SCRIPT: &str = "class A { run() { a_run(); const f = () => { a_arrow(); }; } \
         constructor() { a_ctor(); } }\n\
         class B { run() { b_run(); } constructor() { b_ctor(); } }\n\
         function run() { free_run(); }\nexport const f = () => { free_arrow(); };\n\
         const o = { run() { o_run(); } };\n";
    type Calls = &'static [(&'static str, &'static str)];
    const SCRIPT_CALLERS: Calls = &[
        ("a_run", "A.run Method"),
        ("a_arrow", "A::run::f Function"),
        ("a_ctor", "A.constructor Method"),
        ("b_run", "B.run Method"),
        ("b_ctor", "B.constructor Method"),
        ("free_run", "run Function"),
        ("free_arrow", "f Function"),
        ("o_run", "run Method"),
    ];

    const COMPONENTS: &str = "export function Page({ items, Slot }) {\n  prepare();\n  \
         const onPress = () => { pressed(); };\n  return (\n    <View onPress={onPress}>\n      \
         {items.map((item) => <Row key={item.id} label={format(item)} />)}\n      \
         <Slot />\n      <Text>it's fine</Text>\n      <div />\n    </View>\n  );\n}\n\
         export const Side = () => <Menu.Item onClick={() => clicked()} />;\n\
         function after() { last(); }\n";
    const COMPONENT_CALLERS: Calls = &[
        ("prepare", "Page Function"),
        ("pressed", "onPress Function"),
        ("View", "Page Function"),
        ("items.map", "Page Function"),
        ("Row", "Page Function"),
        ("format", "Page Function"),
        ("Slot", "Page Function"),
        ("Text", "Page Function"),
        ("Menu.Item", "Side Function"),
        ("clicked", "Side Function"),
        ("last", "after Function"),
    ];

    /// The caller of each callee that has no row, with its kind.
    fn callers(conn: &Connection) -> BTreeMap<String, String> {
        conn.prepare(
            "SELECT e.unresolved_callee, s.qualified_name || ' ' || s.symbol_kind \
             FROM structural_edges e JOIN project_symbols s ON s.id = e.caller_symbol_id \
             WHERE e.unresolved_callee IS NOT NULL",
        )
        .unwrap()
        .query_map([], |row| {
            let callee: String = row.get(0)?;
            Ok((
                callee.trim_end_matches(".external").to_string(),
                row.get(1)?,
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    #[test]
    fn test_process_batch_keeps_create_when_followed_by_unknown() {
        let storage = in_memory_storage_with_cozo();
        let (_dir, repo_path) = temp_repo_with_file("lib.rs", "pub fn foo() {}");

        let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());

        let batch = WatchBatch::new(vec![
            WatchEvent {
                path: repo_path.join("src/lib.rs"),
                kind: WatchEventKind::Create,
            },
            WatchEvent {
                path: repo_path.join("src/lib.rs"),
                kind: WatchEventKind::Unknown,
            },
        ]);

        let delta = engine.process_batch(&batch).unwrap();
        assert_eq!(delta.files_processed, 1);
        assert!(delta.nodes_added >= 1);
    }
    #[test]
    fn test_process_batch_delete_one_file() {
        let storage = in_memory_storage_with_cozo();
        let (_dir, repo_path) = temp_repo_with_file("lib.rs", "pub fn foo() {}");

        let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());

        // Pre-seed
        let conn = engine.indexer.storage().get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, parse_status, last_indexed_at) \
             VALUES ('src/lib.rs', 'Rust', 'OK', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
             VALUES (?1, 'crate::foo', 'foo', 'Function', '2026-01-01T00:00:00Z')",
            [file_id],
        )
        .unwrap();
        let _ = conn;

        let batch = WatchBatch::new(vec![WatchEvent {
            path: repo_path.join("src/lib.rs"),
            kind: WatchEventKind::Delete,
        }]);

        let delta = engine.process_batch(&batch).unwrap();
        assert_eq!(delta.files_processed, 1);
        assert_eq!(delta.nodes_added, 0);
        assert_eq!(delta.nodes_removed, 2); // file + foo
        assert_eq!(delta.edges_added, 0);
        assert_eq!(delta.edges_removed, 1); // old qualified name as source

        let cozo = engine.indexer.cozo().unwrap();
        let res = cozo
            .run_script("?[id] := *node{id: id}, id = 'urn:ledgerful:file:src/lib.rs'")
            .unwrap();
        assert_eq!(res.rows.len(), 0);
    }

    #[test]
    fn test_process_batch_parse_failure_skips_file() {
        let storage = in_memory_storage_with_cozo();
        let (_dir, repo_path) = temp_repo_with_file("good.rs", "pub fn good() {}");
        let bad_path = repo_path.join("src/bad.rs");
        // Write invalid UTF-8 to trigger a read failure / PARSE_FAILED
        std::fs::write(&bad_path, vec![0x80, 0x81, 0x82]).unwrap();

        let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());

        let batch = WatchBatch::new(vec![
            WatchEvent {
                path: repo_path.join("src/good.rs"),
                kind: WatchEventKind::Modify,
            },
            WatchEvent {
                path: bad_path,
                kind: WatchEventKind::Modify,
            },
        ]);

        let delta = engine.process_batch(&batch).unwrap();
        assert_eq!(delta.files_processed, 2);
        assert!(delta.nodes_added >= 1);
    }
    #[test]
    fn test_process_batch_no_cozo_graceful() {
        let storage = in_memory_storage_without_cozo();
        let (_dir, repo_path) = temp_repo_with_file("lib.rs", "pub fn foo() {}");

        let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
        let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());

        let batch = WatchBatch::new(vec![WatchEvent {
            path: repo_path.join("src/lib.rs"),
            kind: WatchEventKind::Modify,
        }]);

        let delta = engine.process_batch(&batch).unwrap();
        assert_eq!(delta.files_processed, 1);
        assert_eq!(delta.nodes_added, 0);
        assert_eq!(delta.nodes_removed, 0);
        assert_eq!(delta.edges_added, 0);
        assert_eq!(delta.edges_removed, 0);

        // SQLite should still have the file
        let conn = engine.indexer.storage().get_connection();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM project_files WHERE file_path = 'src/lib.rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }
}
