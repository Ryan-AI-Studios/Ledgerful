use crate::index::bindings::{FileBinding, sort_bindings};
use crate::index::types::{ProjectFile, ProjectSymbol};
use miette::{IntoDiagnostic, Result, miette};
use rusqlite::{Connection, OptionalExtension};

/// The one source of new `project_files` ids for every production writer
/// (0620, decision D7).
///
/// SQLite's implicit `max(rowid) + 1` could hand a file id that CI outcome
/// history still references (even one whose record is already gone) to an
/// unrelated file. The allocator instead starts above
/// `max(MAX(project_files.id), MAX(ci_outcome_history.ci_file_id))`, read
/// once inside the caller's transaction. The caller must hold a write
/// transaction (`BEGIN IMMEDIATE`) so no other writer can commit between the
/// floor read and its inserts; [`FileIdAllocator::begin`] can only check that
/// *a* transaction is open.
#[derive(Debug)]
pub struct FileIdAllocator {
    /// Highest id in use or referenced when the allocator began.
    floor: i64,
    /// Next id to hand out; `None` once the id space is exhausted.
    next: Option<i64>,
}

impl FileIdAllocator {
    /// Reads the id floor on `conn`, which must be inside a transaction.
    pub fn begin(conn: &Connection) -> Result<Self> {
        if conn.is_autocommit() {
            return Err(miette!(
                "project_files ids can only be allocated inside a write transaction"
            ));
        }
        let floor = file_id_floor(conn)?;
        Ok(Self {
            floor,
            next: floor.checked_add(1),
        })
    }

    /// The next id. Fails cleanly (nothing written) when none is left.
    pub fn allocate(&mut self) -> Result<i64> {
        let id = self.next.ok_or_else(|| {
            miette!(
                "project_files id space is exhausted (highest id in use or referenced by CI history: {}). \
                 No file record was written.",
                self.floor
            )
        })?;
        self.next = id.checked_add(1);
        Ok(id)
    }
}

/// `max(MAX(project_files.id), MAX(ci_outcome_history.ci_file_id))`; the
/// history term only when that table exists (hand-made test schemas).
fn file_id_floor(conn: &Connection) -> Result<i64> {
    let files: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(id), 0) FROM main.project_files",
            [],
            |r| r.get(0),
        )
        .into_diagnostic()?;
    let has_history: bool = conn
        .query_row(
            // Identifiers match case-insensitively, as SQLite resolves them
            // (a `CI_OUTCOME_HISTORY` table is the history table).
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_master \
             WHERE type = 'table' AND name = 'ci_outcome_history' COLLATE NOCASE)",
            [],
            |r| r.get(0),
        )
        .into_diagnostic()?;
    let history: i64 = if has_history {
        conn.query_row(
            "SELECT COALESCE(MAX(ci_file_id), 0) FROM main.ci_outcome_history",
            [],
            |r| r.get(0),
        )
        .into_diagnostic()?
    } else {
        0
    };
    Ok(files.max(history))
}

/// Insert a new file record with an explicit (allocated) id.
pub fn insert_file_row_with_id(conn: &Connection, id: i64, pf: &ProjectFile) -> Result<()> {
    conn.execute(
        "INSERT INTO project_files (id, file_path, language, content_hash, git_blob_oid, file_size, mtime_ns, parser_version, parse_status, last_indexed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        rusqlite::params![
            id,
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

/// Full-index adoption (0620 §3.2): rewrite the existing record `id` with the
/// fresh values, the `/`-normalized path, and the three enrichment columns
/// reset, so it equals a freshly inserted record. Exactly one row must change.
pub fn adopt_file_row(conn: &Connection, id: i64, pf: &ProjectFile) -> Result<()> {
    let changed = conn
        .execute(
            "UPDATE project_files SET file_path = ?2, language = ?3, content_hash = ?4, git_blob_oid = ?5, \
             file_size = ?6, mtime_ns = ?7, parser_version = ?8, parse_status = ?9, last_indexed_at = ?10, \
             service_name = NULL, last_touched_at = NULL, last_contributor = NULL WHERE id = ?1",
            rusqlite::params![
                id,
                pf.file_path.replace('\\', "/"),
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
    if changed != 1 {
        return Err(miette!(
            "Could not adopt file record {id} for {}: {changed} rows matched",
            pf.file_path
        ));
    }
    Ok(())
}

/// Incremental and watch write of one file record (0620 §3.2a): the existing
/// record for `pf.file_path` is updated with exactly the column set of the old
/// `ON CONFLICT(file_path) DO UPDATE` (the enrichment columns are kept);
/// otherwise a new record takes the allocator's id. Returns the record's id.
pub fn upsert_file_row_allocated(
    conn: &Connection,
    alloc: &mut FileIdAllocator,
    pf: &ProjectFile,
) -> Result<i64> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM project_files WHERE file_path = ?1",
            [&pf.file_path],
            |row| row.get(0),
        )
        .optional()
        .into_diagnostic()?;
    match existing {
        Some(id) => {
            conn.execute(
                "UPDATE project_files SET language = ?2, content_hash = ?3, git_blob_oid = ?4, file_size = ?5, \
                 mtime_ns = ?6, parser_version = ?7, parse_status = ?8, last_indexed_at = ?9 WHERE id = ?1",
                rusqlite::params![
                    id,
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
            Ok(id)
        }
        None => {
            let id = alloc.allocate()?;
            insert_file_row_with_id(conn, id, pf)?;
            Ok(id)
        }
    }
}

/// The id of the record stored under exactly `file_path`, if any.
pub fn find_file_id_by_exact_path(conn: &Connection, file_path: &str) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM project_files WHERE file_path = ?1",
        [file_path],
        |row| row.get(0),
    )
    .optional()
    .into_diagnostic()
}

/// Enrichment lookup across slash variants (0620, D15): the raw path, the
/// path with `\` replaced by `/`, and with `/` replaced by `\` (exact point
/// lookups, no scan). One match → its id (the record is not rewritten);
/// none → `None`; two or more → `Err` naming them. Mixed-separator paths
/// (`a/b\c`) are not matched.
pub fn find_file_id_by_path_variants(conn: &Connection, path: &str) -> Result<Option<i64>> {
    let mut candidates = vec![
        path.to_string(),
        path.replace('\\', "/"),
        path.replace('/', "\\"),
    ];
    candidates.sort();
    candidates.dedup();
    let mut found: Vec<(i64, String)> = Vec::new();
    for candidate in candidates {
        if let Some(id) = find_file_id_by_exact_path(conn, &candidate)? {
            found.push((id, candidate));
        }
    }
    match found.as_slice() {
        [] => Ok(None),
        [(id, _)] => Ok(Some(*id)),
        many => Err(miette!(
            "File records {} all name `{path}`; refusing to pick one",
            many.iter()
                .map(|(id, p)| format!("{id} ({p})"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only seam (0620 review P2): run once by an enrichment writer
    /// (docs, CI gates) after it has read its file and before it writes its
    /// dependent rows, so a test can interleave a concurrent clear and id reuse.
    pub(crate) static ENRICHMENT_WRITE_GAP: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs and clears the [`ENRICHMENT_WRITE_GAP`] hook, if one is set.
#[cfg(test)]
pub(crate) fn enrichment_write_gap() {
    let hook = ENRICHMENT_WRITE_GAP.with(|slot| slot.borrow_mut().take());
    if let Some(mut hook) = hook {
        hook();
    }
}

/// Test harness (0620, D7): another connection holds the write lock (with an
/// uncommitted write) until `conn`'s busy handler first fires, then commits.
/// A writer that begins `IMMEDIATE` waits and succeeds; one that reads in a
/// deferred transaction first fails on the upgrade without calling the busy
/// handler. Returns the committer (`true` = the wait was observed) and the
/// handler's call count.
#[cfg(test)]
pub(crate) fn hold_write_lock_until_busy(
    db_path: &std::path::Path,
    conn: &mut Connection,
) -> (
    std::thread::JoinHandle<bool>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    let blocker = Connection::open(db_path).expect("blocker");
    blocker
        .busy_timeout(Duration::from_secs(5))
        .expect("busy timeout");
    blocker
        .execute_batch(
            "BEGIN IMMEDIATE; \
             INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('competing_writer', '1');",
        )
        .expect("hold the write lock");
    let (signal, wait) = std::sync::mpsc::channel::<()>();
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let calls_in = calls.clone();
    let start = Instant::now();
    conn.busy_handler(Some(move |_count: i32| {
        if calls_in.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = signal.send(());
        }
        if start.elapsed() > Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
        true
    }))
    .expect("busy handler");
    let committer = std::thread::spawn(move || {
        let seen = wait.recv_timeout(Duration::from_secs(10)).is_ok();
        blocker
            .execute_batch("COMMIT;")
            .expect("commit the blocker");
        seen
    });
    (committer, calls)
}

/// Test-only since 0620: production writers take ids from [`FileIdAllocator`].
#[cfg(test)]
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

/// Test-only since 0620: production writers use [`upsert_file_row_allocated`].
#[cfg(test)]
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
    // Before the deletes: it looks for the rows.
    crate::index::centrality::mark_stale(conn)?;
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
            "DELETE FROM file_uses WHERE file_id IN ({file_id_subquery}) OR callee_symbol_id IN ({symbol_id_subquery})"
        ),
        format!(
            "DELETE FROM api_routes WHERE handler_file_id IN ({file_id_subquery}) OR handler_symbol_id IN ({symbol_id_subquery})"
        ),
        format!("DELETE FROM route_mounts WHERE file_id IN ({file_id_subquery})"),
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
    forget_call_graph_build(conn)
}

/// Dependent-row deletes for [`delete_files_index_rows_on`]: one statement
/// per (table, column), so each can use that column's index where one exists
/// (an `OR` across columns forces a full scan per statement). `{F}` is the
/// batch's file-id set, `{S}` its symbol-id set.
const SET_BASED_DEPENDENT_DELETES: [&str; 23] = [
    "DELETE FROM symbol_centrality WHERE file_id IN {F}",
    "DELETE FROM symbol_centrality WHERE symbol_id IN {S}",
    "DELETE FROM structural_edges WHERE caller_symbol_id IN {S}",
    "DELETE FROM structural_edges WHERE callee_symbol_id IN {S}",
    "DELETE FROM structural_edges WHERE caller_file_id IN {F}",
    "DELETE FROM structural_edges WHERE callee_file_id IN {F}",
    "DELETE FROM file_uses WHERE callee_symbol_id IN {S}",
    "DELETE FROM file_uses WHERE file_id IN {F}",
    "DELETE FROM api_routes WHERE handler_symbol_id IN {S}",
    "DELETE FROM api_routes WHERE handler_file_id IN {F}",
    "DELETE FROM route_mounts WHERE file_id IN {F}",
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
    // Before the deletes: it looks for the rows.
    crate::index::centrality::mark_stale(conn)?;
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
    forget_call_graph_build(conn)
}

/// The call graph no longer covers the indexed files.
pub(crate) fn forget_call_graph_build(conn: &Connection) -> Result<()> {
    crate::index::call_graph::invalidate_call_graph(conn)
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
                crate::index::bindings::merge_binding(existing, info.clone());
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
                crate::index::bindings::merge_binding(existing, info.clone());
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
