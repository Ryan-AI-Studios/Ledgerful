//! Whether the native call graph covers the indexed files (0715).
//!
//! The `index_metadata` keys live here. Readers ask [`call_graph_state`]; none
//! of them looks at a key itself. The state covers native edges only, not SCIP
//! edges.

use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, OptionalExtension};
use std::time::Duration;
use tracing::debug;

/// Present only after a complete build. Every path that deletes edges removes it.
/// Its value is the [`RESOLVE_RULES`] of that build.
const BUILT_KEY: &str = "call_graph_built";
/// Raise this when unchanged sources give different edges. A graph built under
/// other rules then reads as incomplete until it is built again.
pub const RESOLVE_RULES: &str = "35";
/// Duration of the last build, or the budget of an attempt that did not finish.
const BUILD_MS_KEY: &str = "call_graph_build_ms";
/// A new unique value from every writer that deletes edges or changes symbols.
const GENERATION_KEY: &str = "call_graph_generation";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CallGraphState {
    /// A finished build covers the indexed files.
    Complete,
    /// Edges may be missing.
    Incomplete,
    /// No build, no edges and no recorded build duration.
    NeverBuilt,
}

/// The one reader of the call graph state.
pub fn call_graph_state(conn: &Connection) -> Result<CallGraphState> {
    let built = read(conn, BUILT_KEY)?;
    if built.as_deref() == Some(RESOLVE_RULES) {
        return Ok(CallGraphState::Complete);
    }
    if built.is_some() || has_edges(conn)? || read(conn, BUILD_MS_KEY)?.is_some() {
        return Ok(CallGraphState::Incomplete);
    }
    Ok(CallGraphState::NeverBuilt)
}

/// The call graph, the links to tests and the derived tables no longer cover the
/// indexed files. Call it inside the transaction that deletes edges or changes
/// symbols.
pub(crate) fn invalidate(conn: &Connection) -> Result<()> {
    clear_built(conn)?;
    crate::index::test_links::mark_missing(conn)?;
    crate::index::derived_rows::mark_all_missing(conn)?;
    crate::index::centrality::mark_stale(conn)?;
    write(conn, GENERATION_KEY, &uuid::Uuid::new_v4().to_string())
}

pub(crate) fn generation(conn: &Connection) -> Result<Option<String>> {
    read(conn, GENERATION_KEY)
}

pub(crate) fn clear_built(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM main.index_metadata WHERE key = ?1",
        [BUILT_KEY],
    )
    .into_diagnostic()?;
    Ok(())
}

pub(crate) fn set_built(conn: &Connection) -> Result<()> {
    write(conn, BUILT_KEY, RESOLVE_RULES)
}

pub(crate) fn build_ms(conn: &Connection) -> Result<Option<u64>> {
    Ok(read(conn, BUILD_MS_KEY)?.and_then(|value| value.parse().ok()))
}

pub(crate) fn set_build_ms(conn: &Connection, millis: u64) -> Result<()> {
    write(conn, BUILD_MS_KEY, &millis.to_string())
}

/// The rule of every rebuild by the post-commit hook: the last build took at
/// most a third of `remaining`. Gives `remaining` in milliseconds, which the
/// caller stores as the duration in its own committed write before it starts,
/// so that an attempt that is killed is not repeated by the next hook.
pub(crate) fn post_commit_claim(recorded_ms: Option<u64>, remaining: Duration) -> Option<u64> {
    let remaining_ms = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
    let fits = recorded_ms.is_some_and(|millis| millis.saturating_mul(3) <= remaining_ms);
    (remaining_ms > 0 && fits).then_some(remaining_ms)
}

/// Decide whether the post-commit hook rebuilds the graph: it is incomplete and
/// the build fits (see [`post_commit_claim`]).
pub(crate) fn claim_post_commit_rebuild(conn: &Connection, remaining: Duration) -> Result<bool> {
    let state = call_graph_state(conn)?;
    let stored = build_ms(conn)?;
    let claim =
        post_commit_claim(stored, remaining).filter(|_| state == CallGraphState::Incomplete);
    debug!(
        "Post-commit call graph rebuild: claim={claim:?} state={state:?} \
         recorded_ms={stored:?} remaining={remaining:?}"
    );
    if let Some(remaining_ms) = claim {
        set_build_ms(conn, remaining_ms)?;
    }
    Ok(claim.is_some())
}

fn has_edges(conn: &Connection) -> Result<bool> {
    let table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master \
             WHERE type = 'table' AND name = 'structural_edges')",
            [],
            |row| row.get(0),
        )
        .into_diagnostic()?;
    if !table {
        return Ok(false);
    }
    conn.query_row("SELECT EXISTS(SELECT 1 FROM structural_edges)", [], |row| {
        row.get(0)
    })
    .into_diagnostic()
}

fn read(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM index_metadata WHERE key = ?1",
        [key],
        |row| row.get(0),
    )
    .optional()
    .into_diagnostic()
}

fn write(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO main.index_metadata (key, value) VALUES (?1, ?2)",
        [key, value],
    )
    .into_diagnostic()?;
    Ok(())
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
