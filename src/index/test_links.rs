//! Whether `test_mapping` lost rows since it was built (0719).
//!
//! Indexing a file again deletes its links, and only
//! [`TestMapper::extract`](crate::index::test_mapping::TestMapper::extract)
//! builds links. An index without the key is not declared incomplete: unknown is
//! not stale (0135).

use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;

const MISSING_KEY: &str = "test_links_missing";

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
