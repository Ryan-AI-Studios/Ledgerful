use crate::index::bindings::{FileBinding, sort_bindings};
use crate::index::types::{ProjectFile, ProjectSymbol};
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;

pub fn insert_file_row(conn: &Connection, pf: &ProjectFile) -> Result<()> {
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, git_blob_oid, file_size, mtime_ns, parser_version, parse_status, last_indexed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            pf.file_path,
            pf.language,
            pf.content_hash,
            pf.git_blob_oid,
            pf.file_size,
            pf.mtime_ns,
            pf.parser_version,
            pf.parse_status,
            pf.last_indexed_at
        ],
    )
    .into_diagnostic()?;
    Ok(())
}

pub fn upsert_file_row(conn: &Connection, pf: &ProjectFile) -> Result<()> {
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, git_blob_oid, file_size, mtime_ns, parser_version, parse_status, last_indexed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT(file_path) DO UPDATE SET language=excluded.language, content_hash=excluded.content_hash, git_blob_oid=excluded.git_blob_oid, file_size=excluded.file_size, mtime_ns=excluded.mtime_ns, parser_version=excluded.parser_version, parse_status=excluded.parse_status, last_indexed_at=excluded.last_indexed_at",
        rusqlite::params![
            pf.file_path,
            pf.language,
            pf.content_hash,
            pf.git_blob_oid,
            pf.file_size,
            pf.mtime_ns,
            pf.parser_version,
            pf.parse_status,
            pf.last_indexed_at
        ],
    )
    .into_diagnostic()?;
    Ok(())
}

pub fn get_file_id_by_path(conn: &Connection, file_path: &str) -> Result<i64> {
    conn.query_row(
        "SELECT id FROM project_files WHERE file_path = ?1",
        [file_path],
        |row| row.get(0),
    )
    .into_diagnostic()
}

pub fn delete_file_index_dependents(conn: &Connection, file_path: &str) -> Result<()> {
    let file_id_subquery = "SELECT id FROM project_files WHERE file_path = ?1";
    let symbol_id_subquery = "SELECT id FROM project_symbols WHERE file_id IN (SELECT id FROM project_files WHERE file_path = ?1)";
    for statement in [
        format!(
            "DELETE FROM symbol_centrality WHERE file_id IN ({file_id_subquery}) OR symbol_id IN ({symbol_id_subquery})"
        ),
        format!(
            "DELETE FROM structural_edges WHERE caller_file_id IN ({file_id_subquery}) OR callee_file_id IN ({file_id_subquery}) OR caller_symbol_id IN ({symbol_id_subquery}) OR callee_symbol_id IN ({symbol_id_subquery})"
        ),
        format!(
            "DELETE FROM api_routes WHERE handler_file_id IN ({file_id_subquery}) OR handler_symbol_id IN ({symbol_id_subquery})"
        ),
        format!("DELETE FROM data_models WHERE model_file_id IN ({file_id_subquery})"),
        format!("DELETE FROM observability_patterns WHERE file_id IN ({file_id_subquery})"),
        format!(
            "DELETE FROM test_mapping WHERE test_file_id IN ({file_id_subquery}) OR tested_file_id IN ({file_id_subquery}) OR test_symbol_id IN ({symbol_id_subquery}) OR tested_symbol_id IN ({symbol_id_subquery})"
        ),
        format!("DELETE FROM ci_gates WHERE ci_file_id IN ({file_id_subquery})"),
        format!(
            "DELETE FROM env_references WHERE file_id IN ({file_id_subquery}) OR symbol_id IN ({symbol_id_subquery})"
        ),
        format!("DELETE FROM env_declarations WHERE source_file_id IN ({file_id_subquery})"),
        format!("DELETE FROM project_docs WHERE file_id IN ({file_id_subquery})"),
        format!("DELETE FROM file_bindings WHERE file_id IN ({file_id_subquery})"),
    ] {
        conn.execute(&statement, [file_path]).into_diagnostic()?;
    }
    Ok(())
}

/// Dependent-row deletes for [`delete_files_index_rows_on`]: one statement
/// per (table, column), so each can use that column's index where one exists
/// (an `OR` across columns forces a full scan per statement). `{F}` is the
/// batch's file-id set, `{S}` its symbol-id set.
const SET_BASED_DEPENDENT_DELETES: [&str; 20] = [
    "DELETE FROM symbol_centrality WHERE file_id IN {F}",
    "DELETE FROM symbol_centrality WHERE symbol_id IN {S}",
    "DELETE FROM structural_edges WHERE caller_symbol_id IN {S}",
    "DELETE FROM structural_edges WHERE callee_symbol_id IN {S}",
    "DELETE FROM structural_edges WHERE caller_file_id IN {F}",
    "DELETE FROM structural_edges WHERE callee_file_id IN {F}",
    "DELETE FROM api_routes WHERE handler_symbol_id IN {S}",
    "DELETE FROM api_routes WHERE handler_file_id IN {F}",
    "DELETE FROM data_models WHERE model_file_id IN {F}",
    "DELETE FROM observability_patterns WHERE file_id IN {F}",
    "DELETE FROM test_mapping WHERE test_symbol_id IN {S}",
    "DELETE FROM test_mapping WHERE tested_symbol_id IN {S}",
    "DELETE FROM test_mapping WHERE test_file_id IN {F}",
    "DELETE FROM test_mapping WHERE tested_file_id IN {F}",
    "DELETE FROM ci_gates WHERE ci_file_id IN {F}",
    "DELETE FROM env_references WHERE file_id IN {F}",
    "DELETE FROM env_references WHERE symbol_id IN {S}",
    "DELETE FROM env_declarations WHERE source_file_id IN {F}",
    "DELETE FROM project_docs WHERE file_id IN {F}",
    "DELETE FROM file_bindings WHERE file_id IN {F}",
];

/// Set-based [`delete_file_symbols_on`] for many paths (0619): removes every
/// listed file's dependent rows and symbols with one statement per (table,
/// column) instead of a scan per file, so the incremental batch can run it
/// inside its write transaction without holding the writer lock for long.
/// Removes exactly the rows the per-path function removes for each path.
/// Uses connection-local temp tables, dropped before returning; on error
/// the caller's transaction rolls them back with everything else.
pub fn delete_files_index_rows_on(conn: &Connection, file_paths: &[&str]) -> Result<()> {
    if file_paths.is_empty() {
        return Ok(());
    }
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS batch_files (id INTEGER PRIMARY KEY);
         CREATE TEMP TABLE IF NOT EXISTS batch_symbols (id INTEGER PRIMARY KEY);
         DELETE FROM temp.batch_files;
         DELETE FROM temp.batch_symbols;",
    )
    .into_diagnostic()?;
    {
        let mut stmt = conn
            .prepare(
                "INSERT OR IGNORE INTO temp.batch_files (id) \
                 SELECT id FROM project_files WHERE file_path = ?1",
            )
            .into_diagnostic()?;
        for path in file_paths {
            stmt.execute([path]).into_diagnostic()?;
        }
    }
    conn.execute(
        "INSERT OR IGNORE INTO temp.batch_symbols (id) \
         SELECT id FROM project_symbols WHERE file_id IN (SELECT id FROM temp.batch_files)",
        [],
    )
    .into_diagnostic()?;
    for statement in SET_BASED_DEPENDENT_DELETES {
        let sql = statement
            .replace("{F}", "(SELECT id FROM temp.batch_files)")
            .replace("{S}", "(SELECT id FROM temp.batch_symbols)");
        conn.execute(&sql, []).into_diagnostic()?;
    }
    conn.execute(
        "DELETE FROM project_symbols WHERE file_id IN (SELECT id FROM temp.batch_files)",
        [],
    )
    .into_diagnostic()?;
    conn.execute_batch("DROP TABLE temp.batch_files; DROP TABLE temp.batch_symbols;")
        .into_diagnostic()?;
    Ok(())
}

/// Replace all bindings for a file (delete then insert, deterministic order).
pub fn replace_file_bindings(
    conn: &Connection,
    file_id: i64,
    bindings: &[FileBinding],
) -> Result<()> {
    conn.execute("DELETE FROM file_bindings WHERE file_id = ?1", [file_id])
        .into_diagnostic()?;

    if bindings.is_empty() {
        return Ok(());
    }

    let mut sorted = bindings.to_vec();
    sort_bindings(&mut sorted);

    let mut stmt = conn
        .prepare(
            "INSERT INTO file_bindings \
             (file_id, bound_name, source_path, binding_kind, is_enumerable, is_local) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(file_id, bound_name, source_path, binding_kind) DO UPDATE SET \
               is_enumerable=excluded.is_enumerable, is_local=excluded.is_local",
        )
        .into_diagnostic()?;

    for b in &sorted {
        stmt.execute(rusqlite::params![
            file_id,
            b.bound_name,
            b.source_path,
            b.binding_kind,
            b.is_enumerable as i32,
            b.is_local as i32,
        ])
        .into_diagnostic()?;
    }
    Ok(())
}

/// Load bindings for one file as a bound_name → BindingInfo map.
pub fn load_file_bindings_map(
    conn: &Connection,
    file_id: i64,
) -> Result<std::collections::HashMap<String, crate::index::bindings::BindingInfo>> {
    let mut stmt = conn
        .prepare(
            "SELECT bound_name, source_path, binding_kind, is_enumerable, is_local \
             FROM file_bindings WHERE file_id = ?1 \
             ORDER BY bound_name, source_path, binding_kind",
        )
        .into_diagnostic()?;
    let rows = stmt
        .query_map([file_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i32>(3)? != 0,
                row.get::<_, i32>(4)? != 0,
            ))
        })
        .into_diagnostic()?;

    let mut map = std::collections::HashMap::new();
    for row in rows {
        let (bound, source, kind, enumerable, local) = row.into_diagnostic()?;
        let info = crate::index::bindings::BindingInfo {
            source_path: source,
            binding_kind: kind,
            is_enumerable: enumerable,
            is_local: local,
        };
        map.entry(bound)
            .and_modify(|existing: &mut crate::index::bindings::BindingInfo| {
                let better = (info.is_local && info.is_enumerable)
                    && !(existing.is_local && existing.is_enumerable);
                if better {
                    *existing = info.clone();
                }
            })
            .or_insert(info);
    }
    Ok(map)
}

/// Load all file_id → bindings maps (for full call-graph build).
pub fn load_all_file_bindings(
    conn: &Connection,
) -> Result<
    std::collections::HashMap<
        i64,
        std::collections::HashMap<String, crate::index::bindings::BindingInfo>,
    >,
> {
    let mut stmt = conn
        .prepare(
            "SELECT file_id, bound_name, source_path, binding_kind, is_enumerable, is_local \
             FROM file_bindings \
             ORDER BY file_id, bound_name, source_path, binding_kind",
        )
        .into_diagnostic()?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i32>(4)? != 0,
                row.get::<_, i32>(5)? != 0,
            ))
        })
        .into_diagnostic()?;

    let mut by_file: std::collections::HashMap<
        i64,
        std::collections::HashMap<String, crate::index::bindings::BindingInfo>,
    > = std::collections::HashMap::new();
    for row in rows {
        let (file_id, bound, source, kind, enumerable, local) = row.into_diagnostic()?;
        let info = crate::index::bindings::BindingInfo {
            source_path: source,
            binding_kind: kind,
            is_enumerable: enumerable,
            is_local: local,
        };
        let map = by_file.entry(file_id).or_default();
        map.entry(bound)
            .and_modify(|existing| {
                let better = (info.is_local && info.is_enumerable)
                    && !(existing.is_local && existing.is_enumerable);
                if better {
                    *existing = info.clone();
                }
            })
            .or_insert(info);
    }
    Ok(by_file)
}

pub fn insert_symbol_row(conn: &Connection, ps: &ProjectSymbol, file_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, visibility, entrypoint_kind, is_public, cognitive_complexity, cyclomatic_complexity, line_start, line_end, byte_start, byte_end, signature_hash, confidence, evidence, last_indexed_at, metadata) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18) ON CONFLICT(file_id, qualified_name, symbol_kind) DO UPDATE SET symbol_name=excluded.symbol_name, visibility=excluded.visibility, entrypoint_kind=excluded.entrypoint_kind, is_public=excluded.is_public, cognitive_complexity=excluded.cognitive_complexity, cyclomatic_complexity=excluded.cyclomatic_complexity, line_start=excluded.line_start, line_end=excluded.line_end, byte_start=excluded.byte_start, byte_end=excluded.byte_end, signature_hash=excluded.signature_hash, confidence=excluded.confidence, evidence=excluded.evidence, last_indexed_at=excluded.last_indexed_at, metadata=excluded.metadata",
        rusqlite::params![
            file_id,
            ps.qualified_name,
            ps.symbol_name,
            ps.symbol_kind,
            ps.visibility,
            ps.entrypoint_kind,
            ps.is_public as i32,
            ps.cognitive_complexity,
            ps.cyclomatic_complexity,
            ps.line_start,
            ps.line_end,
            ps.byte_start,
            ps.byte_end,
            ps.signature_hash,
            ps.confidence,
            ps.evidence,
            ps.last_indexed_at,
            ps.metadata
        ],
    )
    .into_diagnostic()?;
    Ok(())
}

use crate::state::storage::StorageManager;

/// Delete all symbols for a given file path, including dependent rows.
pub fn delete_file_symbols(storage: &mut StorageManager, file_path: &str) -> Result<()> {
    delete_file_symbols_on(storage.get_connection_mut(), file_path)
}

/// [`delete_file_symbols`] on a caller-supplied connection, so a caller can
/// run it inside its own transaction (0619: the incremental batch deletes and
/// re-inserts each file atomically).
pub fn delete_file_symbols_on(conn: &Connection, file_path: &str) -> Result<()> {
    delete_file_index_dependents(conn, file_path)?;
    conn.execute(
        "DELETE FROM project_symbols WHERE file_id IN (SELECT id FROM project_files WHERE file_path = ?1)",
        [file_path],
    )
    .into_diagnostic()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::storage::StorageManager;

    fn sample_method(qn: &str, name: &str, line: i32) -> ProjectSymbol {
        ProjectSymbol {
            id: None,
            file_id: 0,
            qualified_name: qn.to_string(),
            symbol_name: name.to_string(),
            symbol_kind: "Method".to_string(),
            visibility: Some("public".to_string()),
            entrypoint_kind: "INTERNAL".to_string(),
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: Some(line),
            line_end: Some(line),
            byte_start: Some(line * 10),
            byte_end: Some(line * 10 + 5),
            signature_hash: None,
            metadata: None,
            confidence: 1.0,
            evidence: None,
            last_indexed_at: "now".to_string(),
        }
    }

    #[test]
    fn insert_symbol_row_collapses_overload_to_later_span() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = tmp.path().join("ledger.db");
        let storage = StorageManager::init(&db).expect("init");
        let conn = storage.get_connection();
        insert_file_row(
            conn,
            &ProjectFile {
                id: None,
                file_path: "Store.java".to_string(),
                language: Some("Java".to_string()),
                content_hash: None,
                git_blob_oid: None,
                file_size: None,
                mtime_ns: None,
                parser_version: "1".to_string(),
                parse_status: "OK".to_string(),
                last_indexed_at: "now".to_string(),
            },
        )
        .expect("file row");
        let file_id = conn.last_insert_rowid();
        let first = sample_method("com.example.Store.save", "save", 3);
        let second = sample_method("com.example.Store.save", "save", 4);
        insert_symbol_row(conn, &first, file_id).expect("first save");
        insert_symbol_row(conn, &second, file_id).expect("second save");
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM project_symbols WHERE qualified_name = ?1 AND symbol_kind = ?2",
                rusqlite::params!["com.example.Store.save", "Method"],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(count, 1);
        let line: i32 = conn
            .query_row(
                "SELECT line_start FROM project_symbols WHERE qualified_name = ?1 AND symbol_kind = ?2",
                rusqlite::params!["com.example.Store.save", "Method"],
                |row| row.get(0),
            )
            .expect("line");
        assert_eq!(line, 4);
    }
}
