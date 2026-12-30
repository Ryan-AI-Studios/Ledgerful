use cozo::*;
use miette::Result;
use serde_json::json;
use std::path::Path;
use tracing::debug;

use crate::state::cozo::{init, open_guard, queries};

/// 0628: one Cozo write transaction and the thread that runs it. The worker's
/// clone of the instance, with its pooled SQLite handles, is dropped when its
/// closure returns, so it is gone once `worker` has been joined.
pub(crate) struct WriteTxWorker {
    pub(crate) sender: crossbeam::channel::Sender<TransactionPayload>,
    pub(crate) receiver: crossbeam::channel::Receiver<std::result::Result<NamedRows, cozo::Error>>,
    pub(crate) worker: std::thread::JoinHandle<()>,
}

use crate::state::graph_kinds::{EdgeKind, NodeKind};

/// The command that rebuilds the code graph.
pub const GRAPH_REFRESH_COMMAND: &str = "ledgerful index --incremental --analyze-graph";

// `cozo_meta`, not the schema version: an older release must still open the store.
const BUILD_UNFINISHED: &str =
    "?[value] := *cozo_meta{key: \"graph_build\", value}, value != \"complete\"";
const BUILD_RECORDED: &str = "?[value] := *cozo_meta{key: \"graph_build\", value}";
// A graph of a release that did not record its builds has symbol nodes.
const ANY_SYMBOL: &str = "?[id] := *node{id}, id >= \"urn:ledgerful:symbol:\", \
     id < \"urn:ledgerful:symbol;\" :limit 1";
// A symbol or test node without `qualified_name` has the id of an older release.
const OLD_SYMBOL_IDS: &str = "?[id] := *node{id, metadata}, id >= \"urn:ledgerful:symbol:\", \
     id < \"urn:ledgerful:symbol;\", is_null(maybe_get(metadata, \"qualified_name\"))\n\
     ?[id] := *node{id, metadata}, id >= \"urn:ledgerful:test:\", \
     id < \"urn:ledgerful:test;\", is_null(maybe_get(metadata, \"qualified_name\"))\n\
     :limit 1";

/// Parse Cozo `::columns` type text like `<F32; 768>` or `<F32;0>`.
pub(crate) fn parse_f32_vec_dim(typ: &str) -> Option<usize> {
    let t = typ.trim();
    let rest = t.strip_prefix("<F32;")?;
    let rest = rest.strip_suffix('>')?;
    rest.trim().parse().ok()
}

/// Cozo `::columns` row: `[name, is_key, ordinal, type, ...]`.
pub(crate) fn cozo_column_name_and_type(row: &[DataValue]) -> Option<(String, String)> {
    let name = match row.first() {
        Some(DataValue::Str(s)) => s.to_string(),
        _ => return None,
    };
    if let Some(DataValue::Str(typ)) = row.get(3) {
        return Some((name, typ.to_string()));
    }
    for cell in row.iter().skip(1) {
        if let DataValue::Str(typ) = cell {
            return Some((name, typ.to_string()));
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    pub category: NodeKind,
    pub risk_score: f64,
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub relation: EdgeKind,
    pub confidence: f64,
    pub provenance_id: String,
}

/// Outcome of [`CozoStorage::run_script_classifying_kill`].
#[derive(Debug)]
pub enum CozoScriptOutcome {
    Rows(NamedRows),
    Killed,
}

/// Inspect the **unwrapped** Cozo error (pin uses miette 5). Do not
/// substring-match a script-echo wrap (`CozoDB script error`).
pub(crate) fn is_cozo_eval_killed(err: &(impl std::fmt::Display + std::fmt::Debug)) -> bool {
    let display = err.to_string();
    if display.contains("CozoDB script error") {
        return false;
    }
    if display.contains("Running query is killed before completion") {
        return true;
    }
    format!("{err:?}").contains("eval::killed")
}

pub struct CozoStorage {
    db: DbInstance,
    /// When true, [`Self::run_script`] uses `ScriptMutability::Immutable` so
    /// reviewer / soft-open paths never request mutable Cozo execution.
    is_read_only: bool,
}

impl CozoStorage {
    pub fn new(db_path: &Path) -> Result<Self> {
        Self::new_with_options(db_path, false)
    }

    pub fn new_read_only(db_path: &Path) -> Result<Self> {
        Self::new_with_options(db_path, true)
    }

    pub fn new_in_memory() -> Result<Self> {
        Self::new_with_options(Path::new(""), false)
    }

    /// Create an in-memory storage without running schema setup.
    /// The caller is responsible for calling `setup_schema_with_options`.
    pub fn new_in_memory_bare() -> Result<Self> {
        let db = init::initialize_instance(Path::new(""), false)?;
        Ok(Self {
            db,
            is_read_only: false,
        })
    }

    /// Whether this instance was opened read-only (Immutable script default).
    pub fn is_read_only(&self) -> bool {
        self.is_read_only
    }

    fn new_with_options(db_path: &Path, read_only: bool) -> Result<Self> {
        let requested = db_path;
        // 0628: resolve the store path once. The guard and the backend both use
        // the resolved path, in every mode, so two spellings of one store share
        // one sidecar and one SQLite file name (and with it one rollback journal);
        // a dangling symlink is refused before anything is written.
        let resolved = if db_path.as_os_str().is_empty() {
            std::path::PathBuf::new()
        } else {
            open_guard::resolve_store_path(db_path)?
        };
        let db_path = resolved.as_path();
        #[cfg(test)]
        crate::state::cozo::migration_hooks::fire(
            crate::state::cozo::migration_hooks::Point::StoreResolved,
        )?;
        // 0628: one cross-process guard for the whole writable open (initialize,
        // setup_schema, migrate); dropped when this function returns. Read-only and
        // in-memory opens take none.
        let guard = if !read_only && !db_path.as_os_str().is_empty() {
            let guard = open_guard::acquire(
                db_path,
                open_guard::OPEN_GUARD_POLL,
                open_guard::OPEN_GUARD_BUDGET,
            )?;
            // 0628: the path must still resolve to the store the guard covers;
            // if it changed meanwhile, refuse (the guard is released on return).
            let again = open_guard::resolve_store_path(requested)?;
            if again != resolved {
                return Err(miette::miette!(
                    "the graph store path {} changed while its open guard was being taken: it \
                     resolved to {} and now resolves to {}. Refusing to open it; re-run the \
                     command once the path is stable.",
                    requested.display(),
                    resolved.display(),
                    again.display()
                ));
            }
            Some(guard)
        } else {
            None
        };
        let opened = Self::open_resolved(db_path, read_only);
        // 0628: a migration worker whose join timed out may still hold the store;
        // the guard then outlives it instead of being released here.
        let unjoined = init::take_unjoined_workers();
        if let Some(guard) = guard {
            if unjoined.is_empty() {
                drop(guard);
            } else {
                open_guard::release_after_exit(guard, unjoined);
            }
        }
        opened
    }

    fn open_resolved(db_path: &Path, read_only: bool) -> Result<Self> {
        let db = init::initialize_instance(db_path, read_only)?;
        let storage = Self {
            db,
            is_read_only: read_only,
        };
        if !read_only {
            let include_bridge_tables = crate::bridge::client::is_bridge_enabled_or_default();
            storage.setup_schema_with_options(init::setup_schema::Options {
                include_bridge_tables,
            })?;
        }
        Ok(storage)
    }

    pub fn run_script(&self, script: &str) -> Result<NamedRows> {
        let mutability = if self.is_read_only {
            ScriptMutability::Immutable
        } else {
            ScriptMutability::Mutable
        };
        self.db
            .run_script(script, Default::default(), mutability)
            .map_err(|e| miette::miette!("CozoDB script error: {:?}. Script was: '{}'", e, script))
    }

    /// Run a script and classify Cozo `eval::killed` before the script-echo wrap.
    /// Kill discards this page's rows; other errors still fail.
    pub fn run_script_classifying_kill(
        &self,
        script: &str,
        params: std::collections::BTreeMap<String, DataValue>,
    ) -> Result<CozoScriptOutcome> {
        let mutability = ScriptMutability::Immutable;
        match self.db.run_script(script, params, mutability) {
            Ok(rows) => Ok(CozoScriptOutcome::Rows(rows)),
            Err(e) => {
                if is_cozo_eval_killed(&e) {
                    Ok(CozoScriptOutcome::Killed)
                } else {
                    Err(miette::miette!(
                        "CozoDB script error: {:?}. Script was: '{}'",
                        e,
                        script
                    ))
                }
            }
        }
    }

    pub fn run_script_with_params(
        &self,
        script: &str,
        params: std::collections::BTreeMap<String, DataValue>,
        mutability: ScriptMutability,
    ) -> Result<NamedRows> {
        // Defense-in-depth: never honor Mutable when this instance is RO.
        let mutability = if self.is_read_only {
            ScriptMutability::Immutable
        } else {
            mutability
        };
        self.db
            .run_script(script, params, mutability)
            .map_err(|e| miette::miette!("CozoDB script error: {:?}", e))
    }

    pub fn query_nodes_by_category(&self, category: &str) -> Result<NamedRows> {
        let mut params = std::collections::BTreeMap::new();
        params.insert("cat".into(), DataValue::Str(category.into()));
        self.run_script_with_params(
            "?[id, label] := *node{id, label, category: $cat}",
            params,
            ScriptMutability::Immutable,
        )
    }

    pub fn query_edges_by_source(&self, source: &str, relation: &str) -> Result<NamedRows> {
        let mut params = std::collections::BTreeMap::new();
        params.insert("src".into(), DataValue::Str(source.into()));
        params.insert("rel".into(), DataValue::Str(relation.into()));
        self.run_script_with_params(
            "?[source, target, relation] := *edge{source, target, relation}, source = $src, relation = $rel",
            params,
            ScriptMutability::Immutable,
        )
    }

    pub fn query_edges_by_target(&self, target: &str, relation: &str) -> Result<NamedRows> {
        let mut params = std::collections::BTreeMap::new();
        params.insert("tgt".into(), DataValue::Str(target.into()));
        params.insert("rel".into(), DataValue::Str(relation.into()));
        self.run_script_with_params(
            "?[source, target, relation] := *edge{source, target, relation}, target = $tgt, relation = $rel",
            params,
            ScriptMutability::Immutable,
        )
    }

    pub fn shutdown(self) {
        debug!("Shutting down CozoDB instance");
        drop(self.db);
    }

    pub fn setup_schema(&self) -> Result<()> {
        self.setup_schema_with_options(init::setup_schema::Options::default())
    }

    pub fn setup_schema_with_options(&self, options: init::setup_schema::Options) -> Result<()> {
        init::setup_schema(self, options)
    }

    pub fn migrate_cozo_schema(&self) -> Result<()> {
        init::migrate_cozo_schema(self)
    }

    /// Runs a system query that only reads. As a mutable script it would take
    /// the write lock of the store and wait for another process that writes.
    fn read_system(&self, script: &str) -> Result<NamedRows> {
        self.run_script_with_params(script, Default::default(), ScriptMutability::Immutable)
    }

    pub fn get_relations(&self) -> Result<Vec<String>> {
        let res = self.read_system("::relations")?;
        let mut relations = Vec::new();
        for row in res.rows {
            if let Some(DataValue::Str(name)) = row.first() {
                relations.push(name.to_string());
            }
        }
        Ok(relations)
    }

    pub fn get_indices(&self, relation: &str) -> Result<Vec<String>> {
        let script = format!("::indices {}", relation);
        let res = self.read_system(&script)?;
        let mut indices = Vec::new();
        for row in res.rows {
            if let Some(DataValue::Str(name)) = row.first() {
                indices.push(name.to_string());
            }
        }
        Ok(indices)
    }

    /// Stored `snippet_embedding.embedding` F32 width, if the relation exists.
    /// Walks `::columns` and selects the `embedding` column (not the first row).
    pub fn snippet_embedding_dim(&self) -> Result<Option<usize>> {
        let relations = self.get_relations()?;
        if !relations.contains(&"snippet_embedding".to_string()) {
            return Ok(None);
        }
        let res = self.read_system("::columns snippet_embedding")?;
        for row in res.rows {
            let Some((name, typ)) = cozo_column_name_and_type(&row) else {
                continue;
            };
            if name != "embedding" {
                continue;
            }
            return Ok(parse_f32_vec_dim(&typ).filter(|d| *d > 0));
        }
        Ok(None)
    }

    pub fn verify_embedding_dimension(&self, relation: &str, expected_dim: usize) -> Result<()> {
        if expected_dim == 0 {
            return Err(miette::miette!(
                "Dimension mismatch for relation '{}': expected dimension must be > 0.",
                relation
            ));
        }
        let script = format!("::columns {}", relation);
        let res = self.read_system(&script)?;
        for row in res.rows {
            let Some((name, typ)) = cozo_column_name_and_type(&row) else {
                continue;
            };
            if name != "embedding" {
                continue;
            }
            let expected = format!("<F32; {}>", expected_dim);
            match parse_f32_vec_dim(&typ) {
                Some(0) => {
                    return Err(miette::miette!(
                        "Dimension mismatch for relation '{}': expected {}, found {}.",
                        relation,
                        expected,
                        typ
                    ));
                }
                Some(found) if found != expected_dim => {
                    return Err(miette::miette!(
                        "Dimension mismatch for relation '{}': expected {}, found {}.",
                        relation,
                        expected,
                        typ
                    ));
                }
                Some(_) => {}
                None if typ != expected => {
                    return Err(miette::miette!(
                        "Dimension mismatch for relation '{}': expected {}, found {}.",
                        relation,
                        expected,
                        typ
                    ));
                }
                None => {}
            }
        }
        Ok(())
    }

    pub fn node_count(&self) -> Result<usize> {
        let res = self.run_script(queries::node_count_query())?;
        if let Some(row) = res.rows.first()
            && let Some(DataValue::Num(Num::Int(count))) = row.first()
        {
            return Ok(*count as usize);
        }
        Ok(0)
    }

    pub fn edge_count(&self) -> Result<usize> {
        let res = self.run_script(queries::edge_count_query())?;
        if let Some(row) = res.rows.first()
            && let Some(DataValue::Num(Num::Int(count))) = row.first()
        {
            return Ok(*count as usize);
        }
        Ok(0)
    }

    /// 0628: a write transaction on this instance for the v2 to v3 migration.
    /// While it is open it holds the instance's write lock: any other call on
    /// this `CozoStorage` blocks until it ends, so all migration I/O goes
    /// through the returned handle.
    /// 0628: a write transaction on a worker thread this crate spawns and can
    /// join. Cozo's own `multi_transaction` runs the worker on the rayon pool,
    /// where nobody can wait for it to drop its clone of the instance.
    pub(crate) fn begin_write_tx(&self) -> Result<WriteTxWorker> {
        self.require_writable()?;
        let (sender, payloads) = crossbeam::channel::bounded(1);
        let (results, receiver) = crossbeam::channel::bounded(1);
        let db = self.db.clone();
        #[cfg(test)]
        let exit_gate = crate::state::cozo::migration_hooks::take_worker_exit_gate();
        let worker = std::thread::Builder::new()
            .name("ledgerful-cozo-write-tx".to_string())
            .spawn(move || {
                db.run_multi_transaction(true, payloads, results);
                #[cfg(test)]
                {
                    if let Some(gate) = exit_gate {
                        gate();
                    }
                }
            })
            .map_err(|e| miette::miette!("cannot start the graph store write transaction: {e}"))?;
        Ok(WriteTxWorker {
            sender,
            receiver,
            worker,
        })
    }

    /// Run `scripts` in one write transaction: all of them take effect or none.
    pub(crate) fn run_atomically(
        &self,
        scripts: Vec<(&str, std::collections::BTreeMap<String, DataValue>)>,
    ) -> Result<()> {
        let WriteTxWorker {
            sender,
            receiver,
            worker,
        } = self.begin_write_tx()?;
        let mut outcome: Result<()> = Ok(());
        for (script, params) in scripts {
            // A transaction that could not start has left its error and gone,
            // so the reply is read also when the send fails.
            let _ = sender.send(TransactionPayload::Query((script.to_string(), params)));
            outcome = match receiver.recv() {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(e)) => Err(miette::miette!("CozoDB script error: {e:?}")),
                Err(e) => Err(miette::miette!("CozoDB write transaction ended: {e}")),
            };
            if outcome.is_err() {
                break;
            }
        }
        if outcome.is_ok() {
            let _ = sender.send(TransactionPayload::Commit);
            outcome = match receiver.recv() {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(e)) => Err(miette::miette!("CozoDB commit failed: {e:?}")),
                Err(e) => Err(miette::miette!("CozoDB write transaction ended: {e}")),
            };
        } else {
            let _ = sender.send(TransactionPayload::Abort);
        }
        drop(sender);
        if worker.join().is_err() {
            return Err(miette::miette!("CozoDB write transaction worker panicked"));
        }
        outcome
    }

    fn require_writable(&self) -> Result<()> {
        if self.is_read_only {
            return Err(miette::miette!(
                "CozoStorage is read-only; mutation refused"
            ));
        }
        Ok(())
    }

    pub fn put_node_batch(&self, nodes: &[GraphNode]) -> Result<()> {
        self.insert_nodes(nodes)
    }

    pub fn put_edge_batch(&self, edges: &[GraphEdge]) -> Result<()> {
        self.insert_edges(edges)
    }

    pub fn remove_nodes_by_id(&self, ids: &[String]) -> Result<()> {
        self.require_writable()?;
        if ids.is_empty() {
            return Ok(());
        }
        for chunk in ids.chunks(200) {
            let batch: Vec<Vec<String>> = chunk.iter().map(|id| vec![id.clone()]).collect();
            let script = "?[id] <- $batch :rm node {id}";
            let mut params = std::collections::BTreeMap::new();
            params.insert(
                "batch".to_string(),
                cozo::DataValue::from(serde_json::Value::Array(
                    batch
                        .into_iter()
                        .map(|v| {
                            serde_json::Value::Array(
                                v.into_iter().map(serde_json::Value::String).collect(),
                            )
                        })
                        .collect(),
                )),
            );
            self.run_script_with_params(script, params, cozo::ScriptMutability::Mutable)?;
        }
        Ok(())
    }

    /// Mark the graph as unfinished; the answer is the name of this build.
    pub(crate) fn start_graph_build(&self) -> Result<String> {
        let build = format!("building {}", uuid::Uuid::new_v4());
        let script = format!("?[key, value] <- [[\"graph_build\", \"{build}\"]] :put cozo_meta");
        self.run_script(&script)?;
        Ok(build)
    }

    /// Mark the graph as complete, unless another build has started since: that
    /// one has removed rows of this one and is not done.
    pub(crate) fn finish_graph_build(&self, build: &str) -> Result<()> {
        let script = format!(
            "?[key, value] := *cozo_meta{{key, value: current}}, key == \"graph_build\", \
             current == \"{build}\", value = \"complete\" :put cozo_meta"
        );
        self.run_script(&script)?;
        Ok(())
    }

    /// What to say when no build of the code graph is recorded or visible.
    /// `None` also when the store cannot tell.
    pub fn graph_not_built_notice(&self) -> Option<String> {
        let none_found = |script: &str| {
            self.run_script_with_params(script, Default::default(), ScriptMutability::Immutable)
                .is_ok_and(|res| res.rows.is_empty())
        };
        (none_found(BUILD_RECORDED) && none_found(ANY_SYMBOL)).then(|| {
            "The call graph has not been built for this project. \
             Run `ledgerful index --analyze-graph`."
                .to_string()
        })
    }

    /// Why the symbols of the stored graph cannot be trusted, and the command
    /// that repairs it. `None` for a store that can be read as it is.
    pub fn graph_refresh_notice(&self) -> Option<String> {
        let found = |script: &str| {
            match self.run_script_with_params(
                script,
                Default::default(),
                ScriptMutability::Immutable,
            ) {
                Ok(res) => !res.rows.is_empty(),
                // A store without these tables has no graph; any other failure
                // meets the reader too, who reports it.
                Err(e) => {
                    tracing::debug!("state of the code graph is unknown: {e}");
                    false
                }
            }
        };
        let reason = if found(BUILD_UNFINISHED) {
            "its last build did not finish, or is still running"
        } else if found(OLD_SYMBOL_IDS) {
            "it has symbol ids of an older release"
        } else {
            return None;
        };
        Some(format!(
            "The code graph must be refreshed: {reason}. Run `{GRAPH_REFRESH_COMMAND}`."
        ))
    }

    /// Remove the `relation` edges of these `(source, target)` pairs.
    pub(crate) fn remove_edges(
        &self,
        pairs: &[(String, String)],
        relation: EdgeKind,
    ) -> Result<()> {
        self.require_writable()?;
        if pairs.is_empty() {
            return Ok(());
        }
        let relation = relation.to_string();
        let rows = pairs
            .iter()
            .map(|(source, target)| {
                DataValue::List(Box::new(vec![
                    DataValue::Str(source.as_str().into()),
                    DataValue::Str(target.as_str().into()),
                    DataValue::Str(relation.as_str().into()),
                ]))
            })
            .collect();
        let mut params = std::collections::BTreeMap::new();
        params.insert("batch".to_string(), DataValue::List(Box::new(rows)));
        let script = "?[source, target, relation] <- $batch\n:rm edge {source, target, relation}";
        self.run_script_with_params(script, params, ScriptMutability::Mutable)?;
        Ok(())
    }

    /// Remove every edge into one of `target_ids`, in one pass over the edges.
    pub fn remove_edges_for_target(&self, target_ids: &[String]) -> Result<()> {
        self.require_writable()?;
        if target_ids.is_empty() {
            return Ok(());
        }
        let rows = target_ids
            .iter()
            .map(|id| DataValue::List(Box::new(vec![DataValue::Str(id.as_str().into())])))
            .collect();
        let mut params = std::collections::BTreeMap::new();
        params.insert("batch".to_string(), DataValue::List(Box::new(rows)));
        // `edge` first: it has no index on `target`, so it must be read once.
        let script = "gone[target] <- $batch\n?[source, target, relation] := *edge{source, target, relation}, gone[target]\n:rm edge {source, target, relation}";
        self.run_script_with_params(script, params, ScriptMutability::Mutable)?;
        Ok(())
    }

    pub fn remove_edges_for_source(&self, source_ids: &[String]) -> Result<()> {
        self.require_writable()?;
        if source_ids.is_empty() {
            return Ok(());
        }
        for chunk in source_ids.chunks(200) {
            let batch: Vec<Vec<String>> = chunk.iter().map(|id| vec![id.clone()]).collect();
            let script = "source_input[source] <- $batch\n?[source, target, relation] := source_input[source], *edge{source, target, relation}\n:rm edge {source, target, relation}";
            let mut params = std::collections::BTreeMap::new();
            params.insert(
                "batch".to_string(),
                cozo::DataValue::from(serde_json::Value::Array(
                    batch
                        .into_iter()
                        .map(|v| {
                            serde_json::Value::Array(
                                v.into_iter().map(serde_json::Value::String).collect(),
                            )
                        })
                        .collect(),
                )),
            );
            self.run_script_with_params(script, params, cozo::ScriptMutability::Mutable)?;
        }
        Ok(())
    }

    /// Remove all `snippet_embedding` rows for the given list of file paths.
    ///
    /// Called during incremental re-indexing to prune stale embeddings before
    /// inserting updated ones, ensuring consistency between the KG and the
    /// vector store.
    pub fn remove_snippets_for_files(&self, file_paths: &[String]) -> Result<()> {
        self.require_writable()?;
        if file_paths.is_empty() {
            return Ok(());
        }
        // Check whether the relation exists to avoid errors on fresh repos.
        let relations = self.get_relations()?;
        if !relations.contains(&"snippet_embedding".to_string()) {
            return Ok(());
        }

        let mut list_vals = Vec::new();
        for fp in file_paths {
            list_vals.push(DataValue::Str(fp.clone().into()));
        }

        let mut params = std::collections::BTreeMap::new();
        params.insert("paths".into(), DataValue::List(Box::new(list_vals)));

        let script = "?[file_path, name, line_offset] := *snippet_embedding{file_path, name, line_offset}, file_path in $paths\n:rm snippet_embedding {file_path, name, line_offset}";
        self.run_script_with_params(script, params, ScriptMutability::Mutable)?;
        Ok(())
    }

    pub fn insert_nodes(&self, nodes: &[GraphNode]) -> Result<()> {
        self.require_writable()?;
        if nodes.is_empty() {
            return Ok(());
        }
        for chunk in nodes.chunks(200) {
            let mut node_batch = Vec::new();
            for node in chunk {
                let metadata = node.metadata.as_ref().cloned().unwrap_or(json!({}));
                node_batch.push(json!([
                    node.id,
                    node.label,
                    node.category.to_string(),
                    node.risk_score,
                    metadata
                ]));
            }
            let script = "?[id, label, category, risk_score, metadata] <- $batch :put node";
            let mut params = std::collections::BTreeMap::new();
            params.insert(
                "batch".to_string(),
                cozo::DataValue::from(serde_json::Value::Array(node_batch)),
            );
            self.run_script_with_params(script, params, cozo::ScriptMutability::Mutable)?;
        }
        Ok(())
    }

    pub fn insert_edges(&self, edges: &[GraphEdge]) -> Result<()> {
        self.require_writable()?;
        if edges.is_empty() {
            return Ok(());
        }
        for chunk in edges.chunks(200) {
            let mut edge_batch = Vec::new();
            for edge in chunk {
                edge_batch.push(json!([
                    edge.source,
                    edge.target,
                    edge.relation.to_string(),
                    edge.confidence,
                    edge.provenance_id,
                ]));
            }
            let script =
                "?[source, target, relation, confidence, provenance_id] <- $batch :put edge";
            let mut params = std::collections::BTreeMap::new();
            params.insert(
                "batch".to_string(),
                cozo::DataValue::from(serde_json::Value::Array(edge_batch)),
            );
            self.run_script_with_params(script, params, cozo::ScriptMutability::Mutable)?;
        }
        Ok(())
    }

    pub fn run_community_louvain(&self) -> Result<Vec<(String, i64)>> {
        let script = "
            edges[src, dst] := *edge{source: src, target: dst}
            ?[community_id, node] <~ CommunityDetectionLouvain(edges[src, dst], undirected: true)
        ";
        let res = self.run_script(script)?;
        let mut results = Vec::new();
        for row in res.rows {
            if let (Some(DataValue::List(list)), Some(DataValue::Str(node))) =
                (row.first(), row.get(1))
            {
                let comm_id = list
                    .first()
                    .and_then(|v| match v {
                        DataValue::Num(Num::Int(i)) => Some(*i),
                        _ => None,
                    })
                    .unwrap_or(0);
                results.push((node.to_string(), comm_id));
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_graph_is_complete_only_when_the_last_started_build_is() {
        let storage = CozoStorage::new_in_memory().unwrap();
        let first = storage.start_graph_build().unwrap();
        let second = storage.start_graph_build().unwrap();
        storage.finish_graph_build(&first).unwrap();
        assert!(storage.graph_refresh_notice().is_some());
        storage.finish_graph_build(&second).unwrap();
        assert_eq!(storage.graph_refresh_notice(), None);
    }

    #[test]
    fn test_remove_snippets_for_files() {
        let storage = CozoStorage::new_in_memory().unwrap();

        // Define relation
        storage.run_script(
            ":create snippet_embedding {file_path, name, line_offset => embedding: <F32; 1536>}",
        ).unwrap();

        // Insert dummy data
        let mut params = std::collections::BTreeMap::new();
        let batch = json!([
            ["foo.rs", "func", 0, vec![0.0f32; 1536]],
            ["bar.rs", "func2", 1, vec![0.0f32; 1536]]
        ]);
        params.insert("batch".into(), cozo::DataValue::from(batch));
        storage.run_script_with_params("?[file_path, name, line_offset, embedding] <- $batch\n:put snippet_embedding {file_path, name, line_offset => embedding}", params, cozo::ScriptMutability::Mutable).unwrap();

        // Remove
        storage
            .remove_snippets_for_files(&["foo.rs".to_string()])
            .unwrap();

        // Verify
        let res = storage
            .run_script("?[file_path] := *snippet_embedding{file_path}")
            .unwrap();
        assert_eq!(res.rows.len(), 1);
        let first_row = res.rows.first().unwrap();
        assert_eq!(first_row.first().unwrap(), &DataValue::Str("bar.rs".into()));
    }

    #[test]
    fn setup_schema_without_bridge_tables_omits_turn_session_memory_decision() {
        let storage = CozoStorage::new_in_memory_bare().unwrap();
        storage
            .setup_schema_with_options(init::setup_schema::Options {
                include_bridge_tables: false,
            })
            .unwrap();

        let relations = storage.get_relations().unwrap();
        assert!(!relations.contains(&"Turn".to_string()));
        assert!(!relations.contains(&"Session".to_string()));
        assert!(!relations.contains(&"Memory".to_string()));
        assert!(!relations.contains(&"Decision".to_string()));

        assert!(relations.contains(&"node".to_string()));
        assert!(relations.contains(&"edge".to_string()));
    }

    #[test]
    fn setup_schema_with_bridge_tables_creates_turn_session_memory_decision() {
        let storage = CozoStorage::new_in_memory_bare().unwrap();
        storage
            .setup_schema_with_options(init::setup_schema::Options {
                include_bridge_tables: true,
            })
            .unwrap();

        let relations = storage.get_relations().unwrap();
        assert!(relations.contains(&"Turn".to_string()));
        assert!(relations.contains(&"Session".to_string()));
        assert!(relations.contains(&"Memory".to_string()));
        assert!(relations.contains(&"Decision".to_string()));
    }

    #[test]
    fn parse_f32_vec_dim_accepts_spaced_and_compact_forms() {
        assert_eq!(parse_f32_vec_dim("<F32; 768>"), Some(768));
        assert_eq!(parse_f32_vec_dim("<F32;0>"), Some(0));
        assert_eq!(parse_f32_vec_dim("  <F32; 384>  "), Some(384));
        assert_eq!(parse_f32_vec_dim("Vec<F32>"), None);
    }

    #[test]
    fn snippet_embedding_dim_none_when_relation_missing() {
        let storage = CozoStorage::new_in_memory().unwrap();
        assert_eq!(storage.snippet_embedding_dim().unwrap(), None);
    }

    #[test]
    fn snippet_embedding_dim_selects_embedding_column() {
        let storage = CozoStorage::new_in_memory().unwrap();
        storage
            .run_script(
                ":create snippet_embedding {file_path, name, line_offset => embedding: <F32; 768>}",
            )
            .expect("create snippet_embedding");
        assert_eq!(storage.snippet_embedding_dim().unwrap(), Some(768));
    }

    #[test]
    fn verify_embedding_dimension_rejects_zero_dim_column() {
        let storage = CozoStorage::new_in_memory().unwrap();
        let created = storage.run_script(
            ":create snippet_embedding {file_path, name, line_offset => embedding: <F32; 0>}",
        );
        if created.is_err() {
            return;
        }
        match storage.verify_embedding_dimension("snippet_embedding", 768) {
            Ok(()) => panic!("0-dim column must mismatch 768"),
            Err(e) => {
                let msg = format!("{e:#}");
                assert!(
                    msg.contains("Dimension mismatch"),
                    "expected mismatch, got: {msg}"
                );
            }
        }
    }
}
