use cozo::*;
use miette::Result;
use std::collections::BTreeMap;
use std::path::Path;
use tracing::{debug, info, warn};

use crate::state::cozo::queries::*;
use crate::state::graph_kinds::{EdgeKind, NodeKind};
use crate::state::storage_cozo::{CozoStorage, WriteTxWorker};
use serde_json::json;

pub mod setup_schema {
    /// Controls which optional schema objects are provisioned by
    /// [`super::setup_schema`].
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Options {
        /// Create the vestigial bridge/AI relations (`Turn`, `Session`,
        /// `Memory`, `Decision`) when true. These relations are gated by
        /// `bridge.enabled` so a disabled bridge never touches them.
        pub include_bridge_tables: bool,
    }
}

pub fn setup_schema(storage: &CozoStorage, options: setup_schema::Options) -> Result<()> {
    refuse_pre_v3_urn_shaped(storage)?;
    let existing = storage.get_relations()?;

    if !existing.contains(&"node".to_string()) {
        storage.run_script(CREATE_NODE_TABLE)?;
    }
    if !existing.contains(&"edge".to_string()) {
        storage.run_script(CREATE_EDGE_TABLE)?;
    }
    if !existing.contains(&"ledger_link".to_string()) {
        storage.run_script(CREATE_LEDGER_LINK_TABLE)?;
    }
    if !existing.contains(&"project_symbol".to_string()) {
        storage.run_script(CREATE_PROJECT_SYMBOL_TABLE)?;
    }

    // FTS Index
    if !existing.contains(&"node:fts_idx".to_string()) {
        storage.run_script(CREATE_FTS_INDEX)?;
    }

    // Bridge relations — gated by `bridge.enabled` to keep the default
    // install free of vestigial AI/bridge schema.
    if options.include_bridge_tables {
        if !existing.contains(&"Turn".to_string()) {
            storage.run_script(CREATE_TURN_TABLE)?;
        }
        if !existing.contains(&"Session".to_string()) {
            storage.run_script(CREATE_SESSION_TABLE)?;
        }
        if !existing.contains(&"Memory".to_string()) {
            storage.run_script(CREATE_MEMORY_TABLE)?;
        }
        if !existing.contains(&"Decision".to_string()) {
            storage.run_script(CREATE_DECISION_TABLE)?;
        }
    }

    // Metadata & Migration
    if !existing.contains(&"cozo_meta".to_string()) {
        storage.run_script(":create cozo_meta { key: String => value: String }")?;
        storage.run_script("?[key, value] <- [[\"cozo_schema_version\", \"2\"]] :put cozo_meta")?;
    }

    // Now ensure ledger_entry exists
    let existing = storage.get_relations()?;
    if !existing.contains(&"ledger_entry".to_string()) {
        storage.run_script(CREATE_LEDGER_ENTRY_TABLE)?;
    }

    // K4: Service boundary and communication relations
    let existing = storage.get_relations()?;
    if !existing.contains(&"service_roots".to_string()) {
        storage.run_script(CREATE_SERVICE_ROOTS_TABLE)?;
    }
    if !existing.contains(&"service_dependencies".to_string()) {
        storage.run_script(CREATE_SERVICE_DEPENDENCIES_TABLE)?;
    }

    migrate_cozo_schema(storage)?;

    Ok(())
}

pub fn migrate_cozo_schema(storage: &CozoStorage) -> Result<()> {
    let res =
        storage.run_script("?[value] := *cozo_meta{key: \"cozo_schema_version\", value: value}")?;
    let version = res
        .rows
        .first()
        .and_then(|r| r.first())
        .and_then(|v| {
            if let DataValue::Str(s) = v {
                s.parse::<u32>().ok()
            } else {
                None
            }
        })
        .unwrap_or(1);
    #[cfg(test)]
    super::migration_hooks::fire(super::migration_hooks::Point::VersionRead(version))?;

    if version < 2 {
        info!("[migrate] Upgrading CozoDB schema from v1 to v2");

        // 1. Check if ledger_entry exists before trying to migrate data
        let existing = storage.get_relations()?;
        if existing.contains(&"ledger_entry".to_string()) {
            let current_entries = match storage.run_script("?[id, tx_id, category, entry_type, entity_normalized, change_type, summary, reason, committed_at, is_breaking, verification_status, trace_id] := *ledger_entry{id, tx_id, category, entry_type, entity_normalized, change_type, summary, reason, committed_at, is_breaking, verification_status, trace_id}") {
                 Ok(res) => res,
                 Err(e) => {
                     warn!("Failed to query old ledger_entry for migration: {}. Skipping data migration.", e);
                     NamedRows { headers: Vec::new(), rows: Vec::new(), next: None }
                 }
             };

            storage.run_script("::remove ledger_entry")?;
            storage.run_script(CREATE_LEDGER_ENTRY_TABLE)?;

            if !current_entries.rows.is_empty() {
                let mut script = String::from(
                    "?[id, tx_id, category, entry_type, entity_normalized, change_type, summary, reason, committed_at, is_breaking, verification_status, trace_id, signature, public_key, risk, related_tickets] <- [\n",
                );
                for (i, row) in current_entries.rows.iter().enumerate() {
                    let mut row_vals = Vec::new();
                    for val in row {
                        match val {
                            DataValue::Str(s) => {
                                let escaped = serde_json::to_string(s.as_str())
                                    .unwrap_or_else(|_| "\"\"".to_string());
                                row_vals.push(escaped);
                            }
                            DataValue::Num(Num::Int(n)) => row_vals.push(n.to_string()),
                            DataValue::Bool(b) => row_vals.push(b.to_string()),
                            _ => row_vals.push("null".to_string()),
                        }
                    }

                    // Append empty strings for new signature and public_key,
                    // 'Low' for risk, and '[]' for related_tickets
                    script.push_str(&format!(
                        "  [{}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, \"\", \"\", \"Low\", \"[]\"]{}\n",
                        row_vals[0], row_vals[1], row_vals[2], row_vals[3], row_vals[4], row_vals[5],
                        row_vals[6], row_vals[7], row_vals[8], row_vals[9], row_vals[10], row_vals[11],
                        if i == current_entries.rows.len() - 1 { "" } else { "," }
                    ));
                }

                script.push_str("] :put ledger_entry");
                storage.run_script(&script)?;
            }
        } else {
            // Just create it if it didn't exist
            storage.run_script(CREATE_LEDGER_ENTRY_TABLE)?;
        }

        storage.run_script("?[key, value] <- [[\"cozo_schema_version\", \"2\"]] :put cozo_meta")?;
    }

    if version < 3 {
        info!("[migrate] Upgrading CozoDB schema from v2 to v3 (URN IDs and typed kinds)");
        migrate_v2_to_v3(storage, MIGRATION_PAGE_ROWS)?;
    }

    Ok(())
}

// ---- 0628: early refusal and the atomic v2 to v3 rewrite ---------------------------

/// Every id the v3 migration writes starts with this prefix (`build_urn`).
pub(super) const URN_SCHEME_PREFIX: &str = "urn:ledgerful:";
/// The exclusive end of the prefix interval: `;` (0x3B) follows `:` (0x3A),
/// so a string starts with [`URN_SCHEME_PREFIX`] exactly when it lies in
/// `[URN_SCHEME_PREFIX, URN_SCHEME_END)`. It is also the inclusive start of the
/// high page range.
pub(super) const URN_SCHEME_END: &str = "urn:ledgerful;";
/// Rows read per page of the v2 to v3 rewrite.
pub(super) const MIGRATION_PAGE_ROWS: usize = 1000;
/// The recovery paragraph of a refusal.
const REFUSAL_RECOVERY: &str = " To recover, with no ledgerful process running: (1) create a folder \
such as cozo-snapshot in the state directory (the folder that holds ledger.db and ledger.cozo); \
(2) move into it, and never delete, every file there whose name starts with \"ledger.cozo\" \
(ledger.cozo, ledger.cozo-journal if it exists, ledger.cozo.open.lock); (3) run \"ledgerful index \
--analyze-graph\", which creates a fresh graph store and rebuilds the code graph from ledger.db. \
Plain \"ledgerful index\" does not rebuild the graph. The rebuild does not bring back anything \
that is not derived from the index: graph nodes added by \"ledgerful ledger commit\", imported \
advisory data, semantic or SCIP edges, embeddings (re-run \"ledgerful index --semantic\") and any \
ledger_entry, ledger_link or bridge rows. They stay in the snapshot.";

const VERSION_QUERY: &str = "?[value] := *cozo_meta{key: \"cozo_schema_version\", value: value}";
const PUT_NODES: &str = "?[id, label, category, risk_score, metadata] <- $batch :put node";
const PUT_EDGES: &str =
    "?[source, target, relation, confidence, provenance_id] <- $batch :put edge";
const RM_NODES: &str = "?[id] <- $batch :rm node {id}";
const RM_EDGES: &str = "old_edges[source, target, relation] <- $batch\n?[source, target, relation] := old_edges[source, target, relation], *edge{source, target, relation}\n:rm edge {source, target, relation}";
const EXISTING_NODES: &str = "ids[id] <- $batch\n?[id, label, category, risk_score, metadata] := ids[id], *node{id, label, category, risk_score, metadata}";
const EXISTING_EDGES: &str = "ids[source, target, relation] <- $batch\n?[source, target, relation, confidence, provenance_id] := ids[source, target, relation], *edge{source, target, relation, confidence, provenance_id}";

fn parse_version(rows: &NamedRows) -> u32 {
    rows.rows
        .first()
        .and_then(|r| r.first())
        .and_then(|v| {
            if let DataValue::Str(s) = v {
                s.parse::<u32>().ok()
            } else {
                None
            }
        })
        .unwrap_or(1)
}

fn cell_text(cell: &DataValue) -> String {
    match cell {
        DataValue::Str(s) => s.to_string(),
        other => format!("{other:?}"),
    }
}

/// The three early-stopping probes over the exact prefix interval (never
/// `starts_with`, whose planner bound stops at the prefix plus U+10FFFF). Each
/// runs only when its relation is present; the first hit is returned.
fn detect_urn_shaped(
    run: impl Fn(&str) -> Result<NamedRows>,
    node: bool,
    edge: bool,
) -> Result<Option<(&'static str, String)>> {
    let probes = [
        ("node id", node, "node", "id"),
        ("edge source", edge, "edge", "source"),
        ("edge target", edge, "edge", "target"),
    ];
    for (place, present, relation, column) in probes {
        if !present {
            continue;
        }
        let script = format!(
            "?[{column}] := *{relation}{{{column}}}, {column} >= \"{URN_SCHEME_PREFIX}\", {column} < \"{URN_SCHEME_END}\"\n:limit 1"
        );
        let rows = run(&script)?;
        if let Some(cell) = rows.rows.first().and_then(|r| r.first()) {
            return Ok(Some((place, cell_text(cell))));
        }
    }
    Ok(None)
}

fn refusal(version: u32, place: &str, id: &str) -> miette::Report {
    miette::miette!(
        "refusing to migrate the graph store: it is at schema version {version} but already holds an id that starts with \"{URN_SCHEME_PREFIX}\" ({place}: {id}). That is the footprint of an interrupted or concurrent run of an older ledgerful, and a legacy id that merely looks like one cannot be told apart from it, so ledger.cozo was not changed.{REFUSAL_RECOVERY}"
    )
}

/// 0628: the first statement of `setup_schema`. A pre-v3 store that already
/// holds an urn-shaped id is refused before anything is created, removed or
/// put. It only reads.
fn refuse_pre_v3_urn_shaped(storage: &CozoStorage) -> Result<()> {
    let existing = storage.get_relations()?;
    let has = |name: &str| existing.iter().any(|r| r == name);
    let (has_node, has_edge) = (has("node"), has("edge"));
    if !has_node && !has_edge {
        return Ok(());
    }
    // The version the code after this would see: no cozo_meta means 2
    // (setup_schema creates it at "2"); no row or an unparsable value means 1.
    let version = if has("cozo_meta") {
        parse_version(&storage.run_script(VERSION_QUERY)?)
    } else {
        2
    };
    if version >= 3 {
        return Ok(());
    }
    if let Some((place, id)) = detect_urn_shaped(|q| storage.run_script(q), has_node, has_edge)? {
        return Err(refusal(version, place, &id));
    }
    Ok(())
}

/// The migration's one write transaction. Every exit other than `commit`
/// aborts it on drop. Both `commit` and drop join the worker thread before they
/// return, so the open guard is never released while the worker still holds
/// the instance or its SQLite handles.
pub(super) struct MigrationTx {
    tx: Option<WriteTxWorker>,
}

/// How long ending the transaction waits for the worker to exit once its last
/// reply is in. Only teardown is bounded: the commit itself is not.
const WORKER_EXIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

fn worker_exit_budget() -> std::time::Duration {
    #[cfg(test)]
    {
        if let Some(budget) = super::migration_hooks::worker_exit_budget_override() {
            return budget;
        }
    }
    WORKER_EXIT_BUDGET
}

thread_local! {
    /// Workers whose join timed out on this thread. The open that began them
    /// takes them (`take_unjoined_workers`) and keeps its guard until they exit.
    static UNJOINED_WORKERS: std::cell::RefCell<Vec<std::thread::JoinHandle<()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The write-transaction workers on this thread that have not been joined.
pub(crate) fn take_unjoined_workers() -> Vec<std::thread::JoinHandle<()>> {
    UNJOINED_WORKERS.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

fn keep_unjoined(worker: std::thread::JoinHandle<()>) {
    UNJOINED_WORKERS.with(|slot| slot.borrow_mut().push(worker));
}

/// Drop the sender, drain replies until the worker drops its result sender,
/// then join the worker thread. Bounded by `WORKER_EXIT_BUDGET`: past it an
/// error is returned instead of hanging, and the worker's handle is kept for
/// the open on this thread, which then holds its guard until the worker exits.
fn finish(tx: WriteTxWorker) -> Result<()> {
    let WriteTxWorker {
        sender,
        receiver,
        worker,
    } = tx;
    drop(sender);
    let budget = worker_exit_budget();
    let deadline = std::time::Instant::now() + budget;
    loop {
        match receiver.recv_deadline(deadline) {
            Ok(_) => continue,
            Err(crossbeam::channel::RecvTimeoutError::Disconnected) => break,
            Err(crossbeam::channel::RecvTimeoutError::Timeout) => {
                keep_unjoined(worker);
                return Err(miette::miette!(
                    "the graph store write transaction did not end within {budget:?}"
                ));
            }
        }
    }
    while !worker.is_finished() {
        if std::time::Instant::now() >= deadline {
            keep_unjoined(worker);
            return Err(miette::miette!(
                "the graph store write transaction's worker did not exit within {budget:?}"
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    worker
        .join()
        .map_err(|_| miette::miette!("the graph store write transaction's worker panicked"))?;
    #[cfg(test)]
    let _ = super::migration_hooks::fire(super::migration_hooks::Point::WorkerJoined);
    Ok(())
}

impl MigrationTx {
    pub(super) fn begin(storage: &CozoStorage) -> Result<Self> {
        Ok(Self {
            tx: Some(storage.begin_write_tx()?),
        })
    }

    fn run(&self, script: &str, params: BTreeMap<String, DataValue>) -> Result<NamedRows> {
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| miette::miette!("graph store migration transaction already ended"))?;
        let reply = match tx
            .sender
            .send(TransactionPayload::Query((script.to_string(), params)))
        {
            Ok(()) => match tx.receiver.recv() {
                Ok(Ok(rows)) => Ok(rows),
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(e.to_string()),
            },
            Err(e) => Err(e.to_string()),
        };
        reply.map_err(|e| {
            miette::miette!("graph store migration query failed: {e}\nscript: {script}")
        })
    }

    /// Sends `Commit` and checks the runner's real reply (never
    /// `MultiTransaction::commit`, which ignores the inner error).
    pub(super) fn commit(mut self) -> Result<()> {
        let tx = self
            .tx
            .take()
            .ok_or_else(|| miette::miette!("graph store migration transaction already ended"))?;
        let outcome = match tx.sender.send(TransactionPayload::Commit) {
            Ok(()) => commit_outcome(tx.receiver.recv()),
            Err(e) => Err(miette::miette!(
                "graph store migration commit failed: the transaction is gone ({e})"
            )),
        };
        let finished = finish(tx);
        combine_teardown(outcome, finished)
    }

    /// Rolls the transaction back and waits for the worker, like `Drop`, but
    /// returns the teardown error instead of logging it.
    pub(super) fn abort(mut self) -> Result<()> {
        match self.tx.take() {
            Some(tx) => {
                let _ = tx.sender.send(TransactionPayload::Abort);
                finish(tx)
            }
            None => Ok(()),
        }
    }
}

/// Keeps the migration outcome first and adds a teardown failure to it, so a
/// caller learns why the store may stay locked until the worker exits.
fn combine_teardown(outcome: Result<()>, teardown: Result<()>) -> Result<()> {
    match (outcome, teardown) {
        (Ok(()), teardown) => teardown,
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(t)) => Err(miette::miette!(
            "{e}; the migration worker teardown also failed, so the store stays locked until it exits: {t}"
        )),
    }
}

#[cfg(test)]
impl MigrationTx {
    /// True once the worker has dropped its result sender, that is after it
    /// released the transaction.
    pub(super) fn completion_probe(&self) -> Box<dyn Fn() -> bool> {
        let receiver = self.tx.as_ref().map(|tx| tx.receiver.clone());
        Box::new(move || {
            receiver
                .as_ref()
                .is_some_and(|rx| matches!(rx.try_recv(), Err(e) if e.is_disconnected()))
        })
    }
}

impl Drop for MigrationTx {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            // `finish` drains the abort reply with the rest.
            let _ = tx.sender.send(TransactionPayload::Abort);
            if let Err(e) = finish(tx) {
                warn!("graph store migration rollback: {e}");
            }
        }
    }
}

/// Both layers of the runner's commit reply: the channel and the real
/// `commit_tx()` result. Generic because Cozo's error is a `miette` 5 report.
pub(super) fn commit_outcome<I: std::fmt::Display, E: std::fmt::Display>(
    received: std::result::Result<std::result::Result<NamedRows, I>, E>,
) -> Result<()> {
    match received {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(inner)) => Err(miette::miette!(
            "graph store migration commit failed: {inner}"
        )),
        Err(channel) => Err(miette::miette!(
            "graph store migration commit failed: no reply from the transaction ({channel})"
        )),
    }
}

fn batch(rows: Vec<DataValue>) -> BTreeMap<String, DataValue> {
    let mut params = BTreeMap::new();
    params.insert("batch".to_string(), DataValue::List(Box::new(rows)));
    params
}

fn str_cell(row: &[DataValue], i: usize, what: &str) -> Result<String> {
    match row.get(i) {
        Some(DataValue::Str(s)) => Ok(s.to_string()),
        other => Err(miette::miette!(
            "graph store migration: {what} is not a string: {other:?}"
        )),
    }
}

fn float_cell(row: &[DataValue], i: usize, what: &str, default: f64) -> Result<f64> {
    match row.get(i) {
        Some(DataValue::Num(Num::Float(f))) => Ok(*f),
        Some(DataValue::Num(Num::Int(n))) => Ok(*n as f64),
        Some(_) => Ok(default),
        None => Err(miette::miette!("graph store migration: {what} is missing")),
    }
}

#[derive(Clone, Debug)]
struct NodeRow {
    id: String,
    label: String,
    category: String,
    risk_score: f64,
    metadata: serde_json::Value,
}

impl NodeRow {
    /// The collision order: label, category, risk (`total_cmp`), metadata text.
    fn greater_than(&self, other: &Self) -> bool {
        self.label
            .cmp(&other.label)
            .then_with(|| self.category.cmp(&other.category))
            .then_with(|| self.risk_score.total_cmp(&other.risk_score))
            .then_with(|| self.metadata.to_string().cmp(&other.metadata.to_string()))
            == std::cmp::Ordering::Greater
    }

    fn to_values(&self) -> Vec<DataValue> {
        vec![
            DataValue::Str(self.id.as_str().into()),
            DataValue::Str(self.label.as_str().into()),
            DataValue::Str(self.category.as_str().into()),
            DataValue::from(self.risk_score),
            DataValue::Json(Box::new(JsonData(self.metadata.clone()))),
        ]
    }

    /// A row as stored (already v3).
    fn stored(row: &[DataValue]) -> Result<Self> {
        let metadata = match row.get(4) {
            Some(DataValue::Json(j)) => j.0.clone(),
            other => {
                return Err(miette::miette!(
                    "graph store migration: stored metadata is not JSON: {other:?}"
                ));
            }
        };
        Ok(Self {
            id: str_cell(row, 0, "node id")?,
            label: str_cell(row, 1, "node label")?,
            category: str_cell(row, 2, "node category")?,
            risk_score: float_cell(row, 3, "node risk", 0.0)?,
            metadata,
        })
    }
}

#[derive(Clone, Debug)]
struct EdgeRow {
    source: String,
    target: String,
    relation: String,
    confidence: f64,
    provenance_id: String,
}

type EdgeKey = (String, String, String);

impl EdgeRow {
    /// The collision order: confidence (`total_cmp`), then provenance.
    fn greater_than(&self, other: &Self) -> bool {
        self.confidence
            .total_cmp(&other.confidence)
            .then_with(|| self.provenance_id.cmp(&other.provenance_id))
            == std::cmp::Ordering::Greater
    }

    fn key(&self) -> EdgeKey {
        (
            self.source.clone(),
            self.target.clone(),
            self.relation.clone(),
        )
    }

    fn to_values(&self) -> Vec<DataValue> {
        vec![
            DataValue::Str(self.source.as_str().into()),
            DataValue::Str(self.target.as_str().into()),
            DataValue::Str(self.relation.as_str().into()),
            DataValue::from(self.confidence),
            DataValue::Str(self.provenance_id.as_str().into()),
        ]
    }

    fn stored(row: &[DataValue]) -> Result<Self> {
        Ok(Self {
            source: str_cell(row, 0, "edge source")?,
            target: str_cell(row, 1, "edge target")?,
            relation: str_cell(row, 2, "edge relation")?,
            confidence: float_cell(row, 3, "edge confidence", 1.0)?,
            provenance_id: str_cell(row, 4, "edge provenance")?,
        })
    }
}

/// A v2 node row: (old id, the v3 row). Kind, metadata and risk exactly as
/// the pre-0628 rewrite; non-object JSON metadata is carried through unchanged.
fn v3_node_row(row: &[DataValue]) -> Result<(String, NodeRow)> {
    let old_id = str_cell(row, 0, "node id")?;
    let label = str_cell(row, 1, "node label")?;
    let category = str_cell(row, 2, "node category")?;
    let kind = match category.as_str() {
        "symbol" | "code" => NodeKind::Symbol,
        _ => NodeKind::File,
    };
    let risk_score = float_cell(row, 3, "node risk", 0.0)?;
    let mut metadata = match row.get(4) {
        Some(DataValue::Json(j)) => j.0.clone(),
        Some(_) => json!({}),
        None => {
            return Err(miette::miette!(
                "graph store migration: node metadata is missing"
            ));
        }
    };
    if let Some(obj) = metadata.as_object_mut() {
        obj.insert("schema_version".to_string(), json!("v1"));
    }
    let new = NodeRow {
        id: crate::platform::urn::build_urn(kind, &old_id),
        label,
        category: kind.to_string(),
        risk_score,
        metadata,
    };
    Ok((old_id, new))
}

/// A v2 edge row: (old key, the v3 row). Provenance is copied verbatim.
fn v3_edge_row(row: &[DataValue]) -> Result<(EdgeKey, EdgeRow)> {
    let source = str_cell(row, 0, "edge source")?;
    let target = str_cell(row, 1, "edge target")?;
    let relation = str_cell(row, 2, "edge relation")?;
    let calls = relation == "calls" || relation == "call";
    let kind = if calls {
        NodeKind::Symbol
    } else {
        NodeKind::File
    };
    let new_relation = if calls {
        EdgeKind::Calls
    } else {
        EdgeKind::DependsOn
    };
    let new = EdgeRow {
        source: crate::platform::urn::build_urn(kind, &source),
        target: crate::platform::urn::build_urn(kind, &target),
        relation: new_relation.to_string(),
        confidence: float_cell(row, 3, "edge confidence", 1.0)?,
        provenance_id: str_cell(row, 4, "edge provenance")?,
    };
    Ok(((source, target, relation), new))
}

fn existing_nodes(tx: &MigrationTx, ids: &[String]) -> Result<BTreeMap<String, NodeRow>> {
    let keys = ids
        .iter()
        .map(|id| DataValue::List(Box::new(vec![DataValue::Str(id.as_str().into())])))
        .collect();
    let rows = tx.run(EXISTING_NODES, batch(keys))?;
    let mut out = BTreeMap::new();
    for row in &rows.rows {
        let node = NodeRow::stored(row)?;
        out.insert(node.id.clone(), node);
    }
    Ok(out)
}

fn existing_edges(tx: &MigrationTx, keys: &[EdgeKey]) -> Result<BTreeMap<EdgeKey, EdgeRow>> {
    let cells = keys
        .iter()
        .map(|(s, t, r)| {
            DataValue::List(Box::new(vec![
                DataValue::Str(s.as_str().into()),
                DataValue::Str(t.as_str().into()),
                DataValue::Str(r.as_str().into()),
            ]))
        })
        .collect();
    let rows = tx.run(EXISTING_EDGES, batch(cells))?;
    let mut out = BTreeMap::new();
    for row in &rows.rows {
        let edge = EdgeRow::stored(row)?;
        out.insert(edge.key(), edge);
    }
    Ok(out)
}

/// The low page range (below the prefix interval) and the high one (at or
/// after its end), so the written block between them is never scanned.
fn page_bounds(column: &str) -> [String; 2] {
    [
        format!("{column} < \"{URN_SCHEME_PREFIX}\""),
        format!("{column} >= \"{URN_SCHEME_END}\""),
    ]
}

fn migrate_nodes(tx: &MigrationTx, page_rows: usize) -> Result<()> {
    for bound in page_bounds("id") {
        let script = format!(
            "?[id, label, category, risk_score, metadata] := *node{{id, label, category, risk_score, metadata}}, {bound}\n:limit {page_rows}"
        );
        let mut previous_first: Option<String> = None;
        loop {
            let page = tx.run(&script, BTreeMap::new())?;
            if page.rows.is_empty() {
                break;
            }
            let mut converted: Vec<(String, NodeRow)> = Vec::with_capacity(page.rows.len());
            for row in &page.rows {
                converted.push(v3_node_row(row)?);
            }
            let first = converted
                .iter()
                .map(|(old, _)| old.as_str())
                .min()
                .unwrap_or_default()
                .to_string();
            if previous_first.as_deref() == Some(first.as_str()) {
                return Err(miette::miette!(
                    "graph store migration made no progress at node {first}"
                ));
            }
            previous_first = Some(first);

            let mut winners: BTreeMap<String, NodeRow> = BTreeMap::new();
            for (_, row) in &converted {
                let keep_seen = winners
                    .get(&row.id)
                    .is_some_and(|seen| !row.greater_than(seen));
                if !keep_seen {
                    winners.insert(row.id.clone(), row.clone());
                }
            }
            let ids: Vec<String> = winners.keys().cloned().collect();
            let existing = existing_nodes(tx, &ids)?;
            let puts: Vec<DataValue> = winners
                .values()
                .filter(|row| {
                    existing
                        .get(&row.id)
                        .is_none_or(|stored| row.greater_than(stored))
                })
                .map(|row| DataValue::List(Box::new(row.to_values())))
                .collect();
            if !puts.is_empty() {
                tx.run(PUT_NODES, batch(puts))?;
            }
            let olds = converted
                .iter()
                .map(|(old, _)| {
                    DataValue::List(Box::new(vec![DataValue::Str(old.as_str().into())]))
                })
                .collect();
            tx.run(RM_NODES, batch(olds))?;
        }
    }
    Ok(())
}

fn migrate_edges(tx: &MigrationTx, page_rows: usize) -> Result<()> {
    for bound in page_bounds("source") {
        let script = format!(
            "?[source, target, relation, confidence, provenance_id] := *edge{{source, target, relation, confidence, provenance_id}}, {bound}\n:limit {page_rows}"
        );
        let mut previous_first: Option<EdgeKey> = None;
        loop {
            let page = tx.run(&script, BTreeMap::new())?;
            if page.rows.is_empty() {
                break;
            }
            let mut converted: Vec<(EdgeKey, EdgeRow)> = Vec::with_capacity(page.rows.len());
            for row in &page.rows {
                converted.push(v3_edge_row(row)?);
            }
            let first = converted
                .iter()
                .map(|(old, _)| old)
                .min()
                .cloned()
                .unwrap_or_default();
            if previous_first.as_ref() == Some(&first) {
                return Err(miette::miette!(
                    "graph store migration made no progress at edge {first:?}"
                ));
            }
            previous_first = Some(first);

            let mut winners: BTreeMap<EdgeKey, EdgeRow> = BTreeMap::new();
            for (_, row) in &converted {
                let key = row.key();
                let keep_seen = winners
                    .get(&key)
                    .is_some_and(|seen| !row.greater_than(seen));
                if !keep_seen {
                    winners.insert(key, row.clone());
                }
            }
            let keys: Vec<EdgeKey> = winners.keys().cloned().collect();
            let existing = existing_edges(tx, &keys)?;
            let puts: Vec<DataValue> = winners
                .iter()
                .filter(|(key, row)| {
                    existing
                        .get(*key)
                        .is_none_or(|stored| row.greater_than(stored))
                })
                .map(|(_, row)| DataValue::List(Box::new(row.to_values())))
                .collect();
            if !puts.is_empty() {
                tx.run(PUT_EDGES, batch(puts))?;
            }
            let olds = converted
                .iter()
                .map(|((s, t, r), _)| {
                    DataValue::List(Box::new(vec![
                        DataValue::Str(s.as_str().into()),
                        DataValue::Str(t.as_str().into()),
                        DataValue::Str(r.as_str().into()),
                    ]))
                })
                .collect();
            tx.run(RM_EDGES, batch(olds))?;
        }
    }
    Ok(())
}

/// The ranges are an optimisation of the predicate; this check is the
/// predicate itself.
fn assert_drained(tx: &MigrationTx) -> Result<()> {
    for (what, script) in [
        (
            "node",
            "?[id] := *node{id}, !starts_with(id, \"urn:ledgerful:\")\n:limit 1",
        ),
        (
            "edge",
            "?[source] := *edge{source}, !starts_with(source, \"urn:ledgerful:\")\n:limit 1",
        ),
    ] {
        let rows = tx.run(script, BTreeMap::new())?;
        if let Some(cell) = rows.rows.first().and_then(|r| r.first()) {
            return Err(miette::miette!(
                "graph store migration left a {what} id without the prefix: {}",
                cell_text(cell)
            ));
        }
    }
    Ok(())
}

fn read_version_in(tx: &MigrationTx) -> Result<u32> {
    Ok(parse_version(&tx.run(VERSION_QUERY, BTreeMap::new())?))
}

/// 0628: the v2 to v3 rewrite as one write transaction. The version is
/// re-read inside it (idempotence), an urn-shaped id refuses before any
/// write, rows are paged over two key ranges with typed batches, and exactly
/// one `Commit` is sent, at the end; every other exit aborts.
pub(super) fn migrate_v2_to_v3(storage: &CozoStorage, page_rows: usize) -> Result<()> {
    let tx = MigrationTx::begin(storage)?;
    match migrate_v2_to_v3_in(&tx, page_rows) {
        Ok(true) => tx.commit(),
        // Already at v3: nothing written. Keep the `Drop` rollback, which only
        // logs a teardown failure, as before this path had anything to report.
        Ok(false) => {
            drop(tx);
            Ok(())
        }
        Err(e) => combine_teardown(Err(e), tx.abort()),
    }
}

/// The migration body. `Ok(true)` means rows were rewritten and must be
/// committed; `Ok(false)` means the store is already at v3.
fn migrate_v2_to_v3_in(tx: &MigrationTx, page_rows: usize) -> Result<bool> {
    let version = read_version_in(tx)?;
    #[cfg(test)]
    super::migration_hooks::fire(super::migration_hooks::Point::TxVersionRead(version))?;
    if version >= 3 {
        return Ok(false);
    }
    if version < 2 {
        return Err(miette::miette!(
            "graph store is at schema version {version} inside the v2 to v3 migration; the v1 to v2 step did not run"
        ));
    }
    if let Some((place, id)) = detect_urn_shaped(|q| tx.run(q, BTreeMap::new()), true, true)? {
        return Err(refusal(version, place, &id));
    }
    migrate_nodes(tx, page_rows)?;
    #[cfg(test)]
    super::migration_hooks::fire(super::migration_hooks::Point::AfterNodes)?;
    migrate_edges(tx, page_rows)?;
    assert_drained(tx)?;
    #[cfg(test)]
    super::migration_hooks::fire(super::migration_hooks::Point::AfterEdges)?;
    tx.run(
        "?[key, value] <- [[\"cozo_schema_version\", \"3\"]] :put cozo_meta",
        BTreeMap::new(),
    )?;
    #[cfg(test)]
    super::migration_hooks::fire(super::migration_hooks::Point::BeforeCommit)?;
    Ok(true)
}

pub fn initialize_instance(db_path: &Path, read_only: bool) -> Result<DbInstance> {
    #[cfg(test)]
    super::migration_hooks::fire(super::migration_hooks::Point::BackendOpen(
        db_path.to_path_buf(),
    ))?;
    let engine = if db_path.as_os_str().is_empty() {
        "mem"
    } else {
        "sqlite"
    };
    debug!(
        "CozoStorage selecting engine '{}' for path {:?} (read_only: {})",
        engine, db_path, read_only
    );

    let is_new = engine == "sqlite" && !db_path.exists();

    // Bounded retry loop for a file that cannot be opened yet. The store itself
    // waits five seconds for a database lock, so "database is locked" is final:
    // retrying would multiply that wait.
    let mut retries = 0;
    let max_retries = if read_only { 3 } else { 5 };
    let base_delay_ms = 100;

    let db = loop {
        match DbInstance::new(engine, db_path, Default::default()) {
            Ok(db) => break db,
            Err(e) if engine == "sqlite" && retries < max_retries => {
                let err_debug = format!("{:?}", e).to_lowercase();
                if (err_debug.contains("lock") && !err_debug.contains("database is locked"))
                    || err_debug.contains("access is denied")
                    || err_debug.contains("os error 33")
                    || err_debug.contains("unable to open database file")
                {
                    retries += 1;
                    // Never delete lock files on the read-only open path —
                    // reviewers / soft-open must not mutate the Cozo directory.
                    if retries == 3 && !read_only {
                        // Attempt to clean locks / remove lock files in Cozo directory
                        warn!(
                            "CozoDB locked or blocked. Attempting to clear lock files in directory {:?}",
                            db_path
                        );
                        if let Some(parent) = db_path.parent() {
                            let lock_file = parent.join("ledger.cozo").join("lock");
                            let _ = std::fs::remove_file(lock_file);
                        }
                    }
                    let delay = base_delay_ms * (2u64.pow(retries - 1));
                    debug!("CozoDB is locked, retrying in {}ms", delay);
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                    continue;
                }
                return Err(miette::miette!("Failed to initialize CozoDB: {:?}", e));
            }
            Err(e) => return Err(miette::miette!("Failed to initialize CozoDB: {:?}", e)),
        }
    };

    // Cold Start Verification
    if engine == "sqlite"
        && !is_new
        && let Err(e) = db.run_script(
            GET_RELATIONS,
            Default::default(),
            ScriptMutability::Immutable,
        )
    {
        return Err(miette::miette!(
            "CozoDB Cold Start Verification failed: {}",
            e
        ));
    }

    Ok(db)
}

#[cfg(test)]
mod combine_teardown_tests {
    use super::combine_teardown;

    #[test]
    fn combine_teardown_keeps_the_outcome_first_and_adds_the_teardown_error() {
        assert!(combine_teardown(Ok(()), Ok(())).is_ok());
        let only_teardown = combine_teardown(Ok(()), Err(miette::miette!("teardown timed out")));
        assert_eq!(only_teardown.unwrap_err().to_string(), "teardown timed out");
        let only_outcome = combine_teardown(Err(miette::miette!("commit failed")), Ok(()));
        assert_eq!(only_outcome.unwrap_err().to_string(), "commit failed");
        let both = combine_teardown(
            Err(miette::miette!("commit failed")),
            Err(miette::miette!("teardown timed out")),
        )
        .unwrap_err()
        .to_string();
        let first = both.find("commit failed").expect("outcome kept");
        let second = both.find("teardown timed out").expect("teardown added");
        assert!(first < second, "{both}");
    }
}
