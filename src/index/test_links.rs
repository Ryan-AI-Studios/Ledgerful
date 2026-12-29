//! Whether `test_mapping` lost rows since it was built (0719), and how long a
//! build takes (0836).
//!
//! Indexing a file again deletes its links, and only
//! [`TestMapper::extract`](crate::index::test_mapping::TestMapper::extract)
//! builds links. An index without the key is not declared incomplete: unknown is
//! not stale (0135).

use crate::index::call_graph::{CallGraphState, call_graph_state, post_commit_claim};
use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, OptionalExtension};
use std::time::Duration;
use tracing::debug;

const MISSING_KEY: &str = "test_links_missing";
/// Duration of the last build of the links, or the budget of an attempt that did
/// not finish.
const BUILD_MS_KEY: &str = "test_links_build_ms";

/// For readers that report links.
pub(crate) const MISSING_NOTE: &str = "Links to tests may be missing: files were indexed again since the links were built. `ledgerful index --incremental` rebuilds them.";

/// Call it inside the transaction that deletes links or changes symbols.
pub(crate) fn mark_missing(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO main.index_metadata (key, value) VALUES (?1, '1')",
        [MISSING_KEY],
    )
    .into_diagnostic()?;
    Ok(())
}

/// Call it inside the transaction that replaces all links.
pub(crate) fn mark_complete(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM main.index_metadata WHERE key = ?1",
        [MISSING_KEY],
    )
    .into_diagnostic()?;
    Ok(())
}

/// False when the index cannot tell.
pub(crate) fn are_missing(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM index_metadata WHERE key = ?1)",
        [MISSING_KEY],
        |row| row.get(0),
    )
    .unwrap_or(false)
}

pub(crate) fn build_ms(conn: &Connection) -> Result<Option<u64>> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM index_metadata WHERE key = ?1",
            [BUILD_MS_KEY],
            |row| row.get(0),
        )
        .optional()
        .into_diagnostic()?;
    Ok(value.and_then(|value| value.parse().ok()))
}

pub(crate) fn set_build_ms(conn: &Connection, millis: u64) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO main.index_metadata (key, value) VALUES (?1, ?2)",
        [BUILD_MS_KEY, &millis.to_string()],
    )
    .into_diagnostic()?;
    Ok(())
}

/// Decide whether the post-commit hook builds the links: they are missing, the
/// call graph is not incomplete and the build fits, by the rule of the call
/// graph. Before answering yes, this stores the time that is left as the
/// duration.
///
/// Some links come from the calls and uses of a test file (0833, 0835). The
/// incremental index deletes those of the files it reads again, so links built
/// over an incomplete graph would be short without a note.
pub(crate) fn claim_post_commit_rebuild(conn: &Connection, remaining: Duration) -> Result<bool> {
    let missing = are_missing(conn);
    let graph = call_graph_state(conn)?;
    let stored = build_ms(conn)?;
    let claim = post_commit_claim(stored, remaining)
        .filter(|_| missing && graph != CallGraphState::Incomplete);
    debug!(
        "Post-commit test link rebuild: claim={claim:?} missing={missing} \
         graph={graph:?} recorded_ms={stored:?} remaining={remaining:?}"
    );
    if let Some(remaining_ms) = claim {
        set_build_ms(conn, remaining_ms)?;
    }
    Ok(claim.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::migrations::get_migrations;

    fn index() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn
    }

    #[test]
    fn the_hook_builds_only_missing_links_that_fit() {
        let conn = index();
        let budget = Duration::from_secs(9);
        let claim = || claim_post_commit_rebuild(&conn, budget).unwrap();
        set_build_ms(&conn, 10).unwrap();
        assert!(!claim(), "nothing is missing");

        let conn = index();
        let claim = || claim_post_commit_rebuild(&conn, budget).unwrap();
        mark_missing(&conn).unwrap();
        assert!(!claim(), "no recorded duration");
        set_build_ms(&conn, 3_001).unwrap();
        assert!(!claim(), "too slow");
        set_build_ms(&conn, 3_000).unwrap();
        assert!(claim(), "a third");
    }

    #[test]
    fn the_hook_builds_no_links_over_an_incomplete_graph() {
        let conn = index();
        let budget = Duration::from_secs(9);
        mark_missing(&conn).unwrap();
        set_build_ms(&conn, 10).unwrap();
        // A recorded duration without the built key reads as incomplete.
        crate::index::call_graph::set_build_ms(&conn, 10).unwrap();
        assert!(!claim_post_commit_rebuild(&conn, budget).unwrap());
        assert_eq!(build_ms(&conn).unwrap(), Some(10), "nothing was claimed");
    }

    #[test]
    fn a_link_build_that_stops_before_its_commit_is_not_repeated() {
        let conn = index();
        let budget = Duration::from_secs(9);
        mark_missing(&conn).unwrap();
        set_build_ms(&conn, 10).unwrap();
        assert!(claim_post_commit_rebuild(&conn, budget).unwrap());
        // The attempt stops here: no build, no commit.
        assert!(are_missing(&conn));
        assert_eq!(build_ms(&conn).unwrap(), Some(9_000));
        assert!(!claim_post_commit_rebuild(&conn, budget).unwrap());
    }
}
