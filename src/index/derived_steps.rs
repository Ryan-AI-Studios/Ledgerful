//! 0733: `index` runs four slow steps over the whole project: call graph (with
//! entry points), routes, data models and observability. `--incremental` skips
//! them, all or none, while everything they read and wrote is as the last
//! complete run of this program left it. In doubt they run.

use crate::index::call_graph::{
    CallGraphState, CallGraphStats, call_graph_generation, call_graph_state,
};
use crate::index::data_models::DataModelStats;
use crate::index::derived_rows::{self, DerivedTable};
use crate::index::entrypoint::EntrypointStats;
use crate::index::observability::ObservabilityStats;
use crate::index::orchestrator::lifecycle::is_supported_code_source_path;
use crate::index::routes::RouteStats;
use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use tracing::{debug, info, warn};

const KEY: &str = "derived_steps_done";
/// A digest of the `go.mod` files: they say where a Go call goes (0863) and
/// have no row in `project_files`.
pub(crate) const GO_MODULES_KEY: &str = "go_modules";
/// A digest of what the resolver takes from `Cargo.toml`, `package.json` and
/// the script project files (0872): they have no row that changes with them.
pub(crate) const MANIFESTS_KEY: &str = "resolver_manifests";

/// The names that the output gives the skipped steps.
pub(crate) const STEP_NAMES: [&str; 4] = ["call_graph", "routes", "data_models", "observability"];

const TABLES: [DerivedTable; 3] = [
    DerivedTable::ApiRoutes,
    DerivedTable::DataModels,
    DerivedTable::Observability,
];

/// The options of `index` that decide whether the steps may be skipped.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RunFlags {
    pub(crate) incremental: bool,
    pub(crate) full: bool,
    pub(crate) analyze_graph: bool,
    pub(crate) scip: bool,
    pub(crate) auto_scip: bool,
}

impl RunFlags {
    /// SCIP changes edges without a new call graph generation.
    fn uses_scip(self) -> bool {
        self.scip || self.auto_scip
    }

    fn may_skip(self) -> bool {
        self.incremental && !self.full && !self.analyze_graph && !self.uses_scip()
    }
}

/// The numbers of the four steps. They cannot be read back from the rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StepStats {
    pub(crate) entrypoints: EntrypointStats,
    pub(crate) call_graph: CallGraphStats,
    pub(crate) routes: RouteStats,
    pub(crate) data_models: DataModelStats,
    pub(crate) observability: ObservabilityStats,
}

/// What the steps wrote. An older program that builds the tables again changes
/// no input, but it changes these.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Outputs {
    api_routes: (i64, Option<String>),
    /// The mounts of other files, which the prefixes of the routes come from.
    route_mounts: (i64, Option<i64>),
    data_models: (i64, Option<String>),
    observability_patterns: (i64, Option<String>),
    structural_edges: (i64, Option<i64>),
    symbols_indexed_at: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    inputs: String,
    outputs: Outputs,
    stats: StepStats,
}

/// A run of the steps that can be recorded when it is done.
pub(crate) struct Pending {
    program: String,
    inputs: String,
}

#[derive(Serialize)]
struct SourceRow {
    path: String,
    hash: Option<String>,
    status: String,
    indexed_at: String,
}

/// Identifies the running program, or `None` when it cannot be identified. The
/// size and time of the executable count because an uncommitted build keeps
/// the commit of the last one.
pub(crate) fn current_program() -> Option<String> {
    let sha = env!("LEDGERFUL_GIT_SHA");
    if sha == "unknown" {
        return None;
    }
    // Legitimate: only tells builds apart; at worst the steps run once more.
    // nosemgrep: rust.lang.security.current-exe.current-exe
    let exe = std::env::current_exe().ok()?;
    let meta = std::fs::metadata(exe).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!(
        "{} {sha} {} {}",
        env!("CARGO_PKG_VERSION"),
        meta.len(),
        modified.as_nanos()
    ))
}

/// The stored numbers when the steps can be skipped, else the reason to run.
/// Call it after `incremental_index`, which compares the text of every source
/// file with its row.
pub(crate) fn decide(
    conn: &Connection,
    flags: RunFlags,
    program: Option<&str>,
) -> Result<StepStats, String> {
    let answer = if !flags.may_skip() {
        Err("the options of this run ask for them".to_string())
    } else if let Some(program) = program {
        check(conn, program).unwrap_or_else(|e| Err(format!("the index state cannot be read: {e}")))
    } else {
        Err("this build cannot be identified".to_string())
    };
    if let Err(reason) = &answer {
        info!("Call graph, routes, data models and observability run: {reason}");
    }
    answer
}

fn check(conn: &Connection, program: &str) -> Result<Result<StepStats, String>> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM index_metadata WHERE key = ?1",
            [KEY],
            |row| row.get(0),
        )
        .optional()
        .into_diagnostic()?;
    let Some(stored) = stored else {
        return Ok(Err("no complete run is recorded".to_string()));
    };
    let record: Record = serde_json::from_str(&stored).into_diagnostic()?;
    if record.inputs != inputs(conn, program)? {
        return Ok(Err(
            "the inputs (sources, directory roles or program) changed".to_string(),
        ));
    }
    if record.outputs != outputs(conn)? {
        return Ok(Err("the tables changed since that run".to_string()));
    }
    if call_graph_state(conn)? != CallGraphState::Complete {
        return Ok(Err("the call graph is not complete".to_string()));
    }
    for table in TABLES {
        if !derived_rows::is_current(conn, table)? {
            return Ok(Err(format!("{} is marked or not tracked", table.name())));
        }
    }
    Ok(Ok(record.stats))
}

/// Call it before the first step. It drops the old record, so that a run that
/// stops halfway leaves none. `None`: this run is not to be recorded.
pub(crate) fn begin(
    conn: &Connection,
    flags: RunFlags,
    program: Option<&str>,
) -> Result<Option<Pending>> {
    conn.execute("DELETE FROM main.index_metadata WHERE key = ?1", [KEY])
        .into_diagnostic()?;
    let Some(program) = program.filter(|_| !flags.uses_scip()) else {
        return Ok(None);
    };
    Ok(inputs(conn, program)
        .inspect_err(|e| warn!("The index state cannot be read: {e}"))
        .ok()
        .map(|inputs| Pending {
            program: program.to_string(),
            inputs,
        }))
}

/// Call it after all four steps succeeded. True when the run was recorded.
pub(crate) fn finish(
    conn: &Connection,
    repo_path: &Path,
    pending: &Pending,
    stats: &StepStats,
) -> bool {
    match store(conn, repo_path, pending, stats) {
        Ok(true) => true,
        Ok(false) => {
            info!("Run not recorded: the index or its files changed during it");
            false
        }
        Err(e) => {
            warn!("Run not recorded: {e}");
            false
        }
    }
}

fn store(
    conn: &Connection,
    repo_path: &Path,
    pending: &Pending,
    stats: &StepStats,
) -> Result<bool> {
    // A file edited and reverted during the run would leave its calls in the
    // graph. Before the write lock: this reads every source file.
    if !files_match(conn, repo_path)? {
        return Ok(false);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).into_diagnostic()?;
    if inputs(&tx, &pending.program)? != pending.inputs {
        return Ok(false);
    }
    let record = Record {
        inputs: pending.inputs.clone(),
        outputs: outputs(&tx)?,
        stats: stats.clone(),
    };
    let value = serde_json::to_string(&record).into_diagnostic()?;
    tx.execute(
        "INSERT OR REPLACE INTO main.index_metadata (key, value) VALUES (?1, ?2)",
        [KEY, value.as_str()],
    )
    .into_diagnostic()?;
    tx.commit().into_diagnostic()?;
    debug!("Run recorded");
    Ok(true)
}

/// The rows of source files, deleted ones too. Rows of documents and CI files
/// are left out: the steps that read them always run.
fn source_rows(conn: &Connection) -> Result<Vec<SourceRow>> {
    let mut statement = conn
        .prepare(
            "SELECT file_path, content_hash, parse_status, last_indexed_at \
             FROM project_files ORDER BY file_path",
        )
        .into_diagnostic()?;
    let mut rows = statement
        .query_map([], |row| {
            Ok(SourceRow {
                path: row.get(0)?,
                hash: row.get(1)?,
                status: row.get(2)?,
                indexed_at: row.get(3)?,
            })
        })
        .into_diagnostic()?
        .collect::<std::result::Result<Vec<_>, _>>()
        .into_diagnostic()?;
    rows.retain(|row| is_supported_code_source_path(&row.path.replace('\\', "/")));
    Ok(rows)
}

fn inputs(conn: &Connection, program: &str) -> Result<String> {
    let generation = call_graph_generation(conn)?;
    let files = source_rows(conn)?;
    // Paths only: topology writes its rows again in every run.
    let mut statement = conn
        .prepare("SELECT dir_path FROM project_topology WHERE role = 'GENERATED' ORDER BY dir_path")
        .into_diagnostic()?;
    let generated = statement
        .query_map([], |row| row.get::<_, String>(0))
        .into_diagnostic()?
        .collect::<std::result::Result<Vec<_>, _>>()
        .into_diagnostic()?;
    let metadata = |key: &str| -> Result<Option<String>> {
        conn.query_row(
            "SELECT value FROM index_metadata WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()
        .into_diagnostic()
    };
    let go_modules = metadata(GO_MODULES_KEY)?;
    let manifests = metadata(MANIFESTS_KEY)?;
    let bytes = serde_json::to_vec(&(program, generation, files, generated, go_modules, manifests))
        .into_diagnostic()?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn outputs(conn: &Connection) -> Result<Outputs> {
    let rows = |table: DerivedTable| -> Result<(i64, Option<String>)> {
        conn.query_row(
            &format!(
                "SELECT COUNT(*), MAX(last_indexed_at) FROM {}",
                table.name()
            ),
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .into_diagnostic()
    };
    Ok(Outputs {
        api_routes: rows(DerivedTable::ApiRoutes)?,
        route_mounts: conn
            .query_row("SELECT COUNT(*), MAX(id) FROM route_mounts", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .into_diagnostic()?,
        data_models: rows(DerivedTable::DataModels)?,
        observability_patterns: rows(DerivedTable::Observability)?,
        structural_edges: conn
            .query_row(
                "SELECT COUNT(*), MAX(id) FROM structural_edges",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .into_diagnostic()?,
        symbols_indexed_at: conn
            .query_row(
                "SELECT MAX(last_indexed_at) FROM project_symbols",
                [],
                |row| row.get(0),
            )
            .into_diagnostic()?,
    })
}

/// Whether the files on disk still have the indexed text. One row per
/// normalized path, as in `incremental_index`.
fn files_match(conn: &Connection, repo_path: &Path) -> Result<bool> {
    let mut by_path: HashMap<String, SourceRow> = HashMap::new();
    for row in source_rows(conn)? {
        if row.status == "DELETED" {
            continue;
        }
        let path = row.path.replace('\\', "/");
        let canonical = row.path == path;
        if canonical {
            by_path.insert(path, row);
        } else {
            by_path.entry(path).or_insert(row);
        }
    }
    Ok(by_path.into_iter().all(|(path, row)| {
        crate::util::fs::read_to_string_with_encoding(&repo_path.join(path)).is_ok_and(|content| {
            row.hash.as_deref() == Some(blake3::hash(content.as_bytes()).to_hex().as_str())
        })
    }))
}

#[cfg(test)]
#[path = "derived_steps_tests.rs"]
mod tests;
