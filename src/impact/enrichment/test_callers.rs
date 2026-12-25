//! Which callers of edited code are tests (0782).

use crate::impact::packet::StructuralCoupling;
use crate::impact::path_class::normalize_path;
use crate::index::languages::rust::symbols::cfg_attr_is_exact_test;
use crate::index::test_mapping::is_test_path;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;
use std::collections::HashMap;

struct Row {
    name: String,
    start: Option<i64>,
    end: Option<i64>,
    /// The index calls it a test.
    test: bool,
    /// A `#[cfg(test)]` stands on it, such as on a test module.
    test_only: bool,
}

/// Sets `caller_is_test` for a caller in a test file, a test function, and any
/// function inside an item that is compiled for tests only. Of several symbols
/// with the name of the caller in its file, all must be so.
pub(crate) fn mark_test_callers(
    conn: &Connection,
    couplings: &mut [StructuralCoupling],
) -> Result<()> {
    let mut files: HashMap<String, Vec<Row>> = HashMap::new();
    for coupling in couplings {
        let path = normalize_path(&coupling.caller_file_path.to_string_lossy());
        if is_test_path(&path) {
            coupling.caller_is_test = true;
            continue;
        }
        if !files.contains_key(&path) {
            files.insert(path.clone(), rows_of(conn, &path)?);
        }
        let rows = &files[&path];
        let mut named = rows
            .iter()
            .filter(|row| row.name == coupling.caller_symbol_name)
            .peekable();
        coupling.caller_is_test =
            named.peek().is_some() && named.all(|row| row.test || is_test_only(row, rows));
    }
    Ok(())
}

fn is_test_only(row: &Row, rows: &[Row]) -> bool {
    let (Some(start), Some(end)) = (row.start, row.end) else {
        return row.test_only;
    };
    rows.iter().any(|outer| {
        outer.test_only
            && outer.start.is_some_and(|from| from <= start)
            && outer.end.is_some_and(|to| end <= to)
    })
}

fn rows_of(conn: &Connection, path: &str) -> Result<Vec<Row>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT ps.symbol_name, ps.byte_start, ps.byte_end, ps.entrypoint_kind, ps.metadata
             FROM project_symbols ps
             JOIN project_files pf ON ps.file_id = pf.id
             WHERE pf.file_path = ?1",
        )
        .into_diagnostic()?;
    let rows = statement
        .query_map([path], |row| {
            let kind: String = row.get(3)?;
            let metadata: Option<String> = row.get(4)?;
            let cfg = metadata
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .and_then(|value| value.get("cfg")?.as_str().map(cfg_attr_is_exact_test));
            Ok(Row {
                name: row.get(0)?,
                start: row.get(1)?,
                end: row.get(2)?,
                test: kind == "TEST",
                test_only: cfg.unwrap_or(false),
            })
        })
        .into_diagnostic()?;
    rows.collect::<rusqlite::Result<_>>().into_diagnostic()
}
