//! Staged rebuild and transactional publish for `index --repair-metadata`
//! (0613, decision D7).
//!
//! The candidate index is built by `full_index()` in a private staging
//! database. After a verified online backup, only index-owned rows are
//! replaced on the live database inside one `BEGIN IMMEDIATE` transaction;
//! every preserved table is digested before and after and must be unchanged.
//! `COMMIT` is the success boundary. No path here opens `ledger.cozo`.

use crate::commands::ledger_re_sign::backup::{
    DEFAULT_BACKUP_DEADLINE, backup_ledger_db_verified, nanos_since_epoch, remove_backup_files,
};
use crate::config::model::Config;
use crate::index::ProjectIndexer;
use crate::index::durable_tables::{
    MIXED_TABLES, SchemaInventory, history_file_map, inventory, quote_ident, same_ident,
};
use crate::index::orchestrator::lifecycle::CLEARED_BY_FULL_INDEX;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use camino::Utf8Path;
use miette::{IntoDiagnostic, Result, miette};
use rusqlite::config::DbConfig;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `index_metadata` key set by the repair and cleared only by a successful
/// Cozo graph build (`run_graph_analysis`).
pub(crate) const GRAPH_REFRESH_REQUIRED_KEY: &str = "graph_refresh_required";

/// Points at which a test can inject a failure or a tamper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishStage {
    /// Before the online backup is taken (nothing may have been written yet).
    BeforeBackup,
    /// After the backup copy is verified, before the source is checked for
    /// changes made during the copy.
    BackupCopied,
    /// After the staging database is built, before the publish transaction.
    Staged,
    /// Inside the publish transaction, after the derived tables were deleted.
    DerivedDeleted,
    /// After `COMMIT`, before the staging directory is removed.
    Committed,
}

/// Fault hook: receives the stage and the live connection.
pub(crate) type FaultHook = fn(PublishStage, &Connection) -> Result<()>;

#[derive(Debug, Clone, Copy)]
pub(crate) struct PublishOptions {
    /// SQLite busy timeout on the live writer (bounds `BEGIN IMMEDIATE`).
    pub busy_timeout: Duration,
    /// Bound on waiting for a busy source during the backup.
    pub backup_deadline: Duration,
    /// Test-only fault injection. Production passes `None`.
    pub fault: Option<FaultHook>,
}

impl Default for PublishOptions {
    fn default() -> Self {
        Self {
            busy_timeout: Duration::from_millis(5000),
            backup_deadline: DEFAULT_BACKUP_DEADLINE,
            fault: None,
        }
    }
}

impl PublishOptions {
    fn inject(&self, stage: PublishStage, conn: &Connection) -> Result<()> {
        match self.fault {
            Some(hook) => hook(stage, conn),
            None => Ok(()),
        }
    }
}

/// Counts from one publish.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PublishReport {
    pub files: usize,
    pub symbols: usize,
    pub bindings: usize,
    /// Referenced rows whose file is gone (`parse_status = 'DELETED'`).
    pub tombstoned: usize,
    /// Referenced rows kept byte-identical (file present but not staged).
    pub kept_referenced: usize,
}

/// Result of a committed repair.
#[derive(Debug, Clone)]
pub(crate) struct RepairOutcome {
    pub backup: PathBuf,
    pub report: PublishReport,
    /// Post-commit cleanup warnings (the repair itself succeeded).
    pub warnings: Vec<String>,
}

/// Open the existing live database for writing: no create, no migration, no
/// journal-mode change, no Cozo.
pub(crate) fn open_live_writer(db: &Path, busy_timeout: Duration) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db, flags)
        .map_err(|e| miette!("Could not open {} for repair: {}", db.display(), e))?;
    conn.busy_timeout(busy_timeout).into_diagnostic()?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .into_diagnostic()?;
    Ok(conn)
}

/// `file:` URI for an absolute path, percent-encoding everything but
/// unreserved characters and separators.
pub(crate) fn sqlite_file_uri(path: &Path) -> Result<String> {
    use std::fmt::Write as _;
    let text = path
        .to_str()
        .ok_or_else(|| miette!("Database path {} is not valid UTF-8", path.display()))?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    let mut uri = String::from(if text.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for byte in text.bytes() {
        match byte {
            b'\\' | b'/' => uri.push('/'),
            b if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':') => {
                uri.push(char::from(b))
            }
            b => write!(&mut uri, "%{b:02X}").into_diagnostic()?,
        }
    }
    Ok(uri)
}

fn wal_path(db: &Path) -> PathBuf {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    PathBuf::from(wal)
}

/// A connection that cannot write, checkpoint or create files.
pub(crate) struct NoWriteReader {
    pub conn: Connection,
    /// No `-wal` existed at open: the connection is `immutable=1`.
    pub cold: bool,
}

/// Open the live database without writing anything. With no `-wal` file,
/// `immutable=1` reads the main file only and never creates `-wal`/`-shm`
/// (no WAL means no un-checkpointed data). With a `-wal` file present its
/// committed frames are needed, so a plain read-only open is used (SQLite
/// may update the transient `-shm`; the database and `-wal` are never
/// written). Checkpoint-on-close is disabled in both cases.
pub(crate) fn open_no_write_reader(db: &Path, busy_timeout: Duration) -> Result<NoWriteReader> {
    let cold = !wal_path(db).exists();
    let uri = format!(
        "{}?mode=ro{}",
        sqlite_file_uri(db)?,
        if cold { "&immutable=1" } else { "" }
    );
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&uri, flags)
        .map_err(|e| miette!("Could not open {} read-only: {}", db.display(), e))?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .into_diagnostic()?;
    conn.busy_timeout(busy_timeout).into_diagnostic()?;
    Ok(NoWriteReader { conn, cold })
}

/// Size and modification time of the main database file.
fn file_stamp(db: &Path) -> Result<(u64, Option<std::time::SystemTime>)> {
    let meta =
        std::fs::metadata(db).map_err(|e| miette!("Could not read {}: {}", db.display(), e))?;
    Ok((meta.len(), meta.modified().ok()))
}

/// Create a unique, never-reused staging directory under `state`.
pub(crate) fn create_staging_dir(state: &Path) -> Result<PathBuf> {
    let pid = std::process::id();
    for _ in 0..16 {
        let dir = state.join(format!("repair-staging-{pid}-{}", nanos_since_epoch()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(miette!(
                    "Could not create the repair staging directory {}: {}",
                    dir.display(),
                    e
                ));
            }
        }
    }
    Err(miette!(
        "Could not create a unique repair staging directory under {}",
        state.display()
    ))
}

/// Run `full_index()` into a fresh staging database and validate it.
pub(crate) fn build_staging(root: &Utf8Path, config: &Config, dir: &Path) -> Result<PathBuf> {
    let db = dir.join("ledger.db");
    let storage = StorageManager::init_staging(&db, root.to_owned())?;
    let mut indexer = ProjectIndexer::new(storage, root.to_owned(), config.clone());
    let built = indexer.full_index().and_then(|_| {
        let conn = indexer.storage().get_connection();
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .into_diagnostic()?;
        if !integrity.eq_ignore_ascii_case("ok") {
            return Err(miette!("Staged index failed integrity_check: {integrity}"));
        }
        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .into_diagnostic()?;
        if fk_violations != 0 {
            return Err(miette!(
                "Staged index has {fk_violations} foreign key violations"
            ));
        }
        // Leave a single self-contained file for ATTACH.
        conn.execute_batch("PRAGMA journal_mode = DELETE;")
            .into_diagnostic()?;
        Ok(())
    });
    let closed = indexer.shutdown_storage();
    built?;
    closed?;
    Ok(db)
}

/// Order-independent digest of every preserved table plus schema state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Digest {
    tables: BTreeMap<String, (u64, [u8; 32])>,
    sequences: BTreeMap<String, String>,
    schema: Vec<(String, String, String, Option<String>)>,
    user_version: i64,
}

impl Digest {
    /// Names of what differs between two digests (for the rollback message).
    pub(crate) fn differences(&self, other: &Digest) -> Vec<String> {
        let mut out = Vec::new();
        let names: BTreeSet<&String> = self.tables.keys().chain(other.tables.keys()).collect();
        for name in names {
            if self.tables.get(name) != other.tables.get(name) {
                out.push(format!("table {name}"));
            }
        }
        if self.sequences != other.sequences {
            out.push("sqlite_sequence".to_string());
        }
        if self.schema != other.schema {
            out.push("schema objects".to_string());
        }
        if self.user_version != other.user_version {
            out.push("user_version".to_string());
        }
        out
    }
}

fn hash_value(h: &mut blake3::Hasher, v: ValueRef<'_>) {
    match v {
        ValueRef::Null => {
            h.update(b"N");
        }
        ValueRef::Integer(i) => {
            h.update(b"I");
            h.update(&i.to_le_bytes());
        }
        ValueRef::Real(f) => {
            h.update(b"R");
            h.update(&f.to_bits().to_le_bytes());
        }
        ValueRef::Text(t) => {
            h.update(b"T");
            h.update(&(t.len() as u64).to_le_bytes());
            h.update(t);
        }
        ValueRef::Blob(b) => {
            h.update(b"B");
            h.update(&(b.len() as u64).to_le_bytes());
            h.update(b);
        }
    }
}

fn table_digest(conn: &Connection, table: &str) -> Result<(u64, [u8; 32])> {
    let sql = format!("SELECT * FROM main.{}", quote_ident(table));
    let mut stmt = conn.prepare(&sql).into_diagnostic()?;
    let cols = stmt.column_count();
    let mut rows = stmt.query([]).into_diagnostic()?;
    let mut hashes: Vec<[u8; 32]> = Vec::new();
    while let Some(row) = rows.next().into_diagnostic()? {
        let mut h = blake3::Hasher::new();
        for i in 0..cols {
            hash_value(&mut h, row.get_ref(i).into_diagnostic()?);
        }
        hashes.push(*h.finalize().as_bytes());
    }
    hashes.sort_unstable();
    let mut total = blake3::Hasher::new();
    for row in &hashes {
        total.update(row);
    }
    Ok((hashes.len() as u64, *total.finalize().as_bytes()))
}

/// Digest every preserved table (durable, unclassified, FTS shadow), the
/// `sqlite_sequence` rows of non-written tables, every `sqlite_master` row
/// (without `rootpage`) and `user_version`.
pub(crate) fn durable_digest(conn: &Connection, inv: &SchemaInventory) -> Result<Digest> {
    let mut tables = BTreeMap::new();
    for table in &inv.preserved {
        tables.insert(table.clone(), table_digest(conn, table)?);
    }
    let has_sequence: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .into_diagnostic()?
        > 0;
    let mut sequences = BTreeMap::new();
    if has_sequence {
        let mut stmt = conn
            .prepare("SELECT name, seq FROM main.sqlite_sequence")
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |r| {
                let name: String = r.get(0)?;
                let seq: rusqlite::types::Value = r.get(1)?;
                Ok((name, format!("{seq:?}")))
            })
            .into_diagnostic()?;
        for row in rows {
            let (name, seq) = row.into_diagnostic()?;
            if !inv.is_written(&name) {
                sequences.insert(name, seq);
            }
        }
    }
    let mut stmt = conn
        .prepare("SELECT type, name, tbl_name, sql FROM main.sqlite_master ORDER BY type, name")
        .into_diagnostic()?;
    let schema = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .into_diagnostic()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .into_diagnostic()?;
    let user_version = conn
        .query_row("PRAGMA main.user_version", [], |r| r.get(0))
        .into_diagnostic()?;
    Ok(Digest {
        tables,
        sequences,
        schema,
        user_version,
    })
}

type FkViolation = (String, Option<i64>, String, i64);

fn foreign_key_violations(conn: &Connection) -> Result<BTreeSet<FkViolation>> {
    let mut stmt = conn
        .prepare("PRAGMA main.foreign_key_check")
        .into_diagnostic()?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .into_diagnostic()?
        .collect::<rusqlite::Result<BTreeSet<_>>>()
        .into_diagnostic()
}

fn columns(conn: &Connection, schema: &str, table: &str) -> Result<Vec<String>> {
    let sql = format!("PRAGMA {schema}.table_info({})", quote_ident(table));
    let mut stmt = conn.prepare(&sql).into_diagnostic()?;
    stmt.query_map([], |r| r.get::<_, String>("name"))
        .into_diagnostic()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .into_diagnostic()
}

fn col_list(cols: &[String], prefix: &str) -> String {
    cols.iter()
        .map(|c| format!("{prefix}{}", quote_ident(c)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn count(conn: &Connection, sql: &str) -> Result<usize> {
    let n: i64 = conn.query_row(sql, [], |r| r.get(0)).into_diagnostic()?;
    usize::try_from(n).into_diagnostic()
}

/// Publish the staged index-owned rows onto `live` in one transaction.
///
/// `ATTACH` happens before `BEGIN IMMEDIATE` and `DETACH` after `COMMIT` or
/// `ROLLBACK` (SQLite refuses both inside a transaction). Any failure before
/// `COMMIT` rolls back and leaves the live database unchanged.
pub(crate) fn publish_derived(
    live: &Connection,
    staging_db: &Path,
    root: &Utf8Path,
    opts: &PublishOptions,
) -> Result<PublishReport> {
    let staged_path = staging_db
        .to_str()
        .ok_or_else(|| miette!("Staging path is not valid UTF-8"))?;
    live.execute("ATTACH DATABASE ?1 AS staged", [staged_path])
        .map_err(|e| miette!("Could not attach the staged index: {}", e))?;
    let result = publish_in_transaction(live, root, opts);
    let detached = live.execute_batch("DETACH DATABASE staged");
    match (result, detached) {
        (Ok(report), Ok(())) => Ok(report),
        // The commit already happened; a detach failure only delays cleanup.
        (Ok(report), Err(e)) => {
            tracing::warn!("Could not detach the staged index after commit: {e}");
            Ok(report)
        }
        (Err(e), _) => Err(e),
    }
}

fn publish_in_transaction(
    live: &Connection,
    root: &Utf8Path,
    opts: &PublishOptions,
) -> Result<PublishReport> {
    live.execute_batch("BEGIN IMMEDIATE").map_err(|e| {
        miette!(
            "The database is busy (another Ledgerful command holds the write lock): {}",
            e
        )
    })?;
    match publish_steps(live, root, opts) {
        Ok(report) => match live.execute_batch("COMMIT") {
            Ok(()) => Ok(report),
            Err(e) => {
                let _ = live.execute_batch("ROLLBACK");
                Err(miette!("Commit of the repaired index failed: {}", e))
            }
        },
        Err(e) => {
            let _ = live.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn publish_steps(
    live: &Connection,
    root: &Utf8Path,
    opts: &PublishOptions,
) -> Result<PublishReport> {
    // Inventory and baselines under the writer lock.
    let inv = inventory(live)?;
    inv.check_dependencies()?;
    let fk_baseline = foreign_key_violations(live)?;
    let digest_before = durable_digest(live, &inv)?;

    let main_version: i64 = live
        .query_row("PRAGMA main.user_version", [], |r| r.get(0))
        .into_diagnostic()?;
    let staged_version: i64 = live
        .query_row("PRAGMA staged.user_version", [], |r| r.get(0))
        .into_diagnostic()?;
    if staged_version != main_version {
        return Err(miette!(
            "Staged schema v{staged_version} does not match the live database (v{main_version})"
        ));
    }
    for table in &inv.written {
        if columns(live, "main", table)? != columns(live, "staged", table)? {
            return Err(miette!(
                "Staged table `{table}` has different columns than the live database"
            ));
        }
    }

    // R: project_files rows referenced by preserved history.
    let max_live_id: i64 = live
        .query_row(
            "SELECT COALESCE(MAX(id), 0) FROM main.project_files",
            [],
            |r| r.get(0),
        )
        .into_diagnostic()?;
    // Every file id preserved history points at, including ids whose file
    // record is already gone: none of them may be given to another file.
    let referenced = history_file_map(live, &inv)?;
    let max_ref_id = referenced.keys().next_back().copied().unwrap_or(0);
    let mut last_id = max_live_id.max(max_ref_id);

    live.execute_batch(
        "DROP TABLE IF EXISTS temp.repair_ref_ids;
         DROP TABLE IF EXISTS temp.repair_file_map;
         CREATE TEMP TABLE repair_ref_ids (id INTEGER PRIMARY KEY);
         CREATE TEMP TABLE repair_file_map (staged_id INTEGER PRIMARY KEY, final_id INTEGER NOT NULL UNIQUE);",
    )
    .into_diagnostic()?;
    for id in referenced.keys() {
        live.execute("INSERT INTO temp.repair_ref_ids (id) VALUES (?1)", [id])
            .into_diagnostic()?;
    }

    // Asked before the deletes; the metadata is replaced below.
    let had_centrality = crate::index::centrality::has_scores(live)?;
    // Derived tables: children first, then index metadata.
    for table in CLEARED_BY_FULL_INDEX
        .iter()
        .filter(|t| !MIXED_TABLES.iter().any(|m| same_ident(m, t)))
    {
        live.execute(&format!("DELETE FROM main.{}", quote_ident(table)), [])
            .into_diagnostic()?;
    }
    // 0715, 0836: the build durations outlive the edges and links they measured.
    let call_graph_build_ms = crate::index::call_graph::build_ms(live)?;
    let test_links_build_ms = crate::index::test_links::build_ms(live)?;
    live.execute("DELETE FROM main.index_metadata", [])
        .into_diagnostic()?;
    opts.inject(PublishStage::DerivedDeleted, live)?;

    // project_files reconciliation (spec §3.3 step 5d).
    let file_cols: Vec<String> = columns(live, "main", "project_files")?
        .into_iter()
        .filter(|c| c != "id")
        .collect();
    live.execute(
        "INSERT INTO temp.repair_file_map (staged_id, final_id) \
         SELECT s.id, l.id FROM staged.project_files s \
         JOIN main.project_files l ON l.file_path = s.file_path",
        [],
    )
    .into_diagnostic()?;
    live.execute(
        &format!(
            "UPDATE main.project_files SET ({cols}) = \
             (SELECT {scols} FROM staged.project_files s WHERE s.file_path = main.project_files.file_path) \
             WHERE file_path IN (SELECT file_path FROM staged.project_files)",
            cols = col_list(&file_cols, ""),
            scols = col_list(&file_cols, "s."),
        ),
        [],
    )
    .into_diagnostic()?;
    // SQLite gives the next ordinary insert max(id) + 1. Keep the id
    // high-water mark at or above every referenced id (dangling included):
    // when no new file will raise it and the rows that stay would lower it,
    // keep the highest unreferenced row (tombstoned below if its file is gone).
    let new_file_count = count(
        live,
        "SELECT COUNT(*) FROM staged.project_files \
         WHERE id NOT IN (SELECT staged_id FROM temp.repair_file_map)",
    )?;
    if new_file_count == 0 {
        let remaining_max: i64 = live
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM main.project_files \
                 WHERE file_path IN (SELECT file_path FROM staged.project_files) \
                 OR id IN (SELECT id FROM temp.repair_ref_ids)",
                [],
                |r| r.get(0),
            )
            .into_diagnostic()?;
        if remaining_max < max_ref_id {
            live.execute(
                "INSERT INTO temp.repair_ref_ids (id) \
                 SELECT MAX(id) FROM main.project_files \
                 WHERE file_path NOT IN (SELECT file_path FROM staged.project_files) \
                 AND id NOT IN (SELECT id FROM temp.repair_ref_ids) \
                 HAVING MAX(id) >= ?1",
                [max_ref_id],
            )
            .into_diagnostic()?;
        }
    }
    live.execute(
        "DELETE FROM main.project_files \
         WHERE file_path NOT IN (SELECT file_path FROM staged.project_files) \
         AND id NOT IN (SELECT id FROM temp.repair_ref_ids)",
        [],
    )
    .into_diagnostic()?;
    let unstaged_referenced: Vec<(i64, String)> = {
        let mut stmt = live
            .prepare(
                "SELECT id, file_path FROM main.project_files \
                 WHERE file_path NOT IN (SELECT file_path FROM staged.project_files) ORDER BY id",
            )
            .into_diagnostic()?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .into_diagnostic()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .into_diagnostic()?
    };
    let mut report = PublishReport::default();
    for (id, path) in &unstaged_referenced {
        if root.join(path).exists() {
            report.kept_referenced += 1;
        } else {
            live.execute(
                "UPDATE main.project_files SET parse_status = 'DELETED' WHERE id = ?1",
                [id],
            )
            .into_diagnostic()?;
            report.tombstoned += 1;
        }
    }
    let new_staged_ids: Vec<i64> = {
        let mut stmt = live
            .prepare(
                "SELECT id FROM staged.project_files \
                 WHERE id NOT IN (SELECT staged_id FROM temp.repair_file_map) ORDER BY id",
            )
            .into_diagnostic()?;
        stmt.query_map([], |r| r.get(0))
            .into_diagnostic()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .into_diagnostic()?
    };
    let insert_file = format!(
        "INSERT INTO main.project_files (id, {cols}) SELECT ?1, {scols} FROM staged.project_files s WHERE s.id = ?2",
        cols = col_list(&file_cols, ""),
        scols = col_list(&file_cols, "s."),
    );
    for staged_id in new_staged_ids {
        let final_id = last_id.checked_add(1).ok_or_else(|| {
            miette!(
                "Cannot give a new file an id: the file id space is exhausted (highest id {last_id}).                  Nothing was changed."
            )
        })?;
        last_id = final_id;
        live.execute(&insert_file, [final_id, staged_id])
            .into_diagnostic()?;
        live.execute(
            "INSERT INTO temp.repair_file_map (staged_id, final_id) VALUES (?1, ?2)",
            [staged_id, final_id],
        )
        .into_diagnostic()?;
    }
    report.files = count(live, "SELECT COUNT(*) FROM staged.project_files")?;

    // Symbols and bindings with mapped file ids.
    for (table, slot) in [("project_symbols", 0usize), ("file_bindings", 1usize)] {
        let cols: Vec<String> = columns(live, "main", table)?
            .into_iter()
            .filter(|c| c != "id" && c != "file_id")
            .collect();
        let inserted = live
            .execute(
                &format!(
                    "INSERT INTO main.{t} (file_id, {cols}) \
                     SELECT m.final_id, {scols} FROM staged.{t} s \
                     JOIN temp.repair_file_map m ON m.staged_id = s.file_id ORDER BY s.id",
                    t = quote_ident(table),
                    cols = col_list(&cols, ""),
                    scols = col_list(&cols, "s."),
                ),
                [],
            )
            .into_diagnostic()?;
        let staged_rows = count(
            live,
            &format!("SELECT COUNT(*) FROM staged.{}", quote_ident(table)),
        )?;
        if inserted != staged_rows {
            return Err(miette!(
                "Published {inserted} of {staged_rows} staged {table} rows"
            ));
        }
        if slot == 0 {
            report.symbols = inserted;
        } else {
            report.bindings = inserted;
        }
    }
    live.execute(
        "INSERT INTO main.index_metadata (key, value) SELECT key, value FROM staged.index_metadata",
        [],
    )
    .into_diagnostic()?;
    live.execute(
        "INSERT OR REPLACE INTO main.index_metadata (key, value) VALUES (?1, ?2)",
        [
            GRAPH_REFRESH_REQUIRED_KEY,
            // The generation: unique per repair; a graph build clears only
            // the generation it observed.
            chrono::Utc::now()
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
                .as_str(),
        ],
    )
    .into_diagnostic()?;
    // 0715: the publish deleted edges and changed symbols.
    crate::index::call_graph::invalidate_call_graph(live)?;
    if had_centrality {
        crate::index::centrality::set_stale(live)?;
    }
    if let Some(millis) = call_graph_build_ms {
        crate::index::call_graph::set_build_ms(live, millis)?;
    }
    if let Some(millis) = test_links_build_ms {
        crate::index::test_links::set_build_ms(live, millis)?;
    }
    live.execute_batch("DROP TABLE temp.repair_ref_ids; DROP TABLE temp.repair_file_map;")
        .into_diagnostic()?;

    // Checks before COMMIT.
    let fk_after = foreign_key_violations(live)?;
    let new_violations: Vec<&FkViolation> = fk_after.difference(&fk_baseline).collect();
    if !new_violations.is_empty() {
        return Err(miette!(
            "Repair would add foreign key violations: {new_violations:?}"
        ));
    }
    let referenced_after = history_file_map(live, &inv)?;
    if referenced_after != referenced {
        let changed: Vec<String> = referenced
            .iter()
            .filter(|(id, path)| referenced_after.get(id) != Some(path))
            .map(|(id, path)| match path {
                Some(path) => format!("{id} ({path})"),
                None => format!("{id} (missing)"),
            })
            .collect();
        return Err(miette!(
            "History would point at different files after the repair: {}",
            changed.join(", ")
        ));
    }
    let max_after: i64 = live
        .query_row(
            "SELECT COALESCE(MAX(id), 0) FROM main.project_files",
            [],
            |r| r.get(0),
        )
        .into_diagnostic()?;
    let exposed: Vec<String> = referenced
        .iter()
        .filter(|(id, path)| path.is_none() && **id > max_after)
        .map(|(id, _)| id.to_string())
        .collect();
    if !exposed.is_empty() {
        return Err(miette!(
            "Repair refused: CI history references missing file record(s) {} above every \
             remaining file id, so the next new file could take one of those ids. \
             Nothing was changed.",
            exposed.join(", ")
        ));
    }
    let digest_after = durable_digest(live, &inv)?;
    if digest_after != digest_before {
        return Err(miette!(
            "Preserved data changed during the repair ({}); rolled back",
            digest_before.differences(&digest_after).join(", ")
        ));
    }
    Ok(report)
}

/// Remove the staging directory; failure is reported, never fatal.
fn cleanup_staging(dir: &Path) -> Option<String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => None,
        Err(e) => Some(format!(
            "Could not remove the repair staging directory {}: {}. It is safe to delete.",
            dir.display(),
            e
        )),
    }
}

/// Backup, staged rebuild and transactional publish for the live database.
///
/// Every error before `COMMIT` leaves the live database unchanged, removes the
/// staging directory (best effort) and names the backup when one exists.
pub(crate) fn run_repair_pipeline(
    layout: &Layout,
    config: &Config,
    opts: &PublishOptions,
) -> Result<RepairOutcome> {
    let state = layout.state_subdir();
    let db = state.join("ledger.db");
    // Nothing that can write the live database, or create its companions, is
    // opened before the backup is verified.
    let db_path = db.as_std_path();
    let source = open_no_write_reader(db_path, opts.busy_timeout)?;
    let cold_stamp = if source.cold {
        Some(file_stamp(db_path)?)
    } else {
        None
    };
    opts.inject(PublishStage::BeforeBackup, &source.conn)?;
    let receipt = backup_ledger_db_verified(&source.conn, db_path, opts.backup_deadline)?;
    if let Err(e) = opts.inject(PublishStage::BackupCopied, &source.conn) {
        remove_backup_files(&receipt.path);
        return Err(e);
    }
    drop(source);
    // An immutable read takes no lock: refuse if a writer started meanwhile.
    if let Some(stamp) = cold_stamp
        && (wal_path(db_path).exists() || file_stamp(db_path)? != stamp)
    {
        remove_backup_files(&receipt.path);
        return Err(miette!(
            "The database changed while the backup was being taken; nothing was changed. \
             Retry the repair when no other Ledgerful command is running."
        ));
    }
    let backup = receipt.path;
    let with_backup = |e: miette::Report| {
        miette!(
            "Repair failed; the live database is unchanged. Backup kept at {}.\n{}",
            backup.display(),
            e
        )
    };
    let live = open_live_writer(db.as_std_path(), opts.busy_timeout).map_err(with_backup)?;

    let staging_dir = create_staging_dir(state.as_std_path()).map_err(with_backup)?;
    let published = build_staging(&layout.root, config, &staging_dir)
        .and_then(|staged| {
            opts.inject(PublishStage::Staged, &live)?;
            Ok(staged)
        })
        .and_then(|staged| publish_derived(&live, &staged, &layout.root, opts));
    let report = match published {
        Ok(report) => report,
        Err(e) => {
            if let Some(warning) = cleanup_staging(&staging_dir) {
                tracing::warn!("{warning}");
            }
            return Err(with_backup(e));
        }
    };

    // COMMIT happened: from here on nothing can turn success into failure.
    let after_commit = opts.inject(PublishStage::Committed, &live);
    drop(live);
    let mut warnings = Vec::new();
    let cleanup = match after_commit {
        Ok(()) => cleanup_staging(&staging_dir),
        Err(e) => Some(format!(
            "Could not remove the repair staging directory {}: {}. It is safe to delete.",
            staging_dir.display(),
            e
        )),
    };
    warnings.extend(cleanup);
    Ok(RepairOutcome {
        backup,
        report,
        warnings,
    })
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier, mpsc};

    struct Fx {
        _tmp: tempfile::TempDir,
        layout: Layout,
    }

    impl Fx {
        fn db(&self) -> PathBuf {
            self.layout
                .state_subdir()
                .join("ledger.db")
                .into_std_path_buf()
        }

        fn state(&self) -> PathBuf {
            self.layout.state_subdir().into_std_path_buf()
        }

        fn write(&self, rel: &str, content: &str) {
            let path = self.layout.root.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(path, content).expect("write");
        }

        fn conn(&self) -> Connection {
            Connection::open(self.db()).expect("open live")
        }

        fn backups(&self) -> Vec<PathBuf> {
            std::fs::read_dir(self.state())
                .expect("read state")
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().ends_with(".bak"))
                .collect()
        }

        fn staging_dirs(&self) -> Vec<PathBuf> {
            std::fs::read_dir(self.state())
                .expect("read state")
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("repair-staging-"))
                })
                .collect()
        }
    }

    /// Indexed live DB (no Cozo) with durable ledger, evidence and history rows.
    fn fixture() -> Fx {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8");
        let layout = Layout::new(&root);
        std::fs::create_dir_all(layout.state_subdir()).expect("state");
        let fx = Fx { _tmp: tmp, layout };
        fx.write("src/keep.rs", "pub fn keep_fn() {}\n");
        fx.write("src/old.rs", "pub fn old_fn() {}\n");
        fx.write(".github/workflows/ci.yml", "name: ci\n");

        let storage = StorageManager::init_staging(&fx.db(), root.clone()).expect("live db");
        let mut indexer = ProjectIndexer::new(storage, root, Config::default());
        indexer.full_index().expect("baseline index");
        indexer.shutdown_storage().expect("close");

        let conn = fx.conn();
        conn.execute_batch(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parser_version, parse_status, last_indexed_at)
               VALUES ('.github/workflows/ci.yml', 'YAML', 'h', 9, '1', 'OK', '2026-01-01T00:00:00Z');
             INSERT INTO transactions (tx_id, status, category, entity, entity_normalized, session_id, started_at, summary)
               VALUES ('tx-1', 'COMMITTED', 'FEATURE', 'src', 'src', 'sess', '2026-01-01T00:00:00Z', 'first');
             INSERT INTO ledger_entries (tx_id, category, entity, entity_normalized, change_type, summary, reason, committed_at)
               VALUES ('tx-1', 'FEATURE', 'src', 'src', 'MODIFY', 'probe summary', 'r', '2026-01-01T00:00:00Z');
             INSERT INTO chain_head (id, latest_entry_hash, genesis, length, updated_at)
               VALUES (1, 'hash-1', 'genesis', 1, '2026-01-01T00:00:00Z');
             INSERT INTO change_evidence_scopes (repo_scope, scope_guard, created_at)
               VALUES ('scope', zeroblob(32), '2026-01-01T00:00:00Z');
             INSERT INTO analysis_baselines (name, baseline_schema, payload_kind, identity_json, payload_json, payload_digest, created_at)
               VALUES ('base', 1, 'k', '{}', '{}', 'd', '2026-01-01T00:00:00Z');
             INSERT INTO change_evidence_names (repo_scope, baseline_name) VALUES ('scope', 'base');
             INSERT INTO embeddings (entity_type, entity_id, content_hash, model_name, dimensions, vector)
               VALUES ('ci_diff', 'd1', 'c', 'm', 1, X'00');",
        )
        .expect("seed durable rows");
        let emb: i64 = conn.last_insert_rowid();
        for path in ["src/keep.rs", "src/old.rs", ".github/workflows/ci.yml"] {
            conn.execute(
                "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
                 SELECT ?1, id, ?2, 'gha', 'pass', 'abc' FROM project_files WHERE file_path = ?2",
                rusqlite::params![emb, path],
            )
            .expect("history");
        }
        drop(conn);
        fx
    }

    /// Digest of every table in `main` (written and preserved) plus sequences.
    fn full_snapshot(conn: &Connection) -> BTreeMap<String, (u64, [u8; 32])> {
        let mut names: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM pragma_table_list WHERE schema = 'main' AND type IN ('table', 'shadow')")
                .expect("tables");
            stmt.query_map([], |r| r.get(0))
                .expect("q")
                .collect::<rusqlite::Result<Vec<String>>>()
                .expect("c")
        };
        names.retain(|n| n != "sqlite_schema" && n != "sqlite_temp_schema");
        names
            .into_iter()
            .map(|n| {
                let d = table_digest(conn, &n).expect("digest");
                (n, d)
            })
            .collect()
    }

    fn fast_opts(fault: Option<FaultHook>) -> PublishOptions {
        PublishOptions {
            busy_timeout: Duration::from_millis(200),
            backup_deadline: Duration::from_secs(5),
            fault,
        }
    }

    fn symbol_names(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT symbol_name FROM project_symbols ORDER BY symbol_name")
            .expect("prepare");
        stmt.query_map([], |r| r.get(0))
            .expect("q")
            .collect::<rusqlite::Result<Vec<String>>>()
            .expect("c")
    }

    fn fail_at_staging(stage: PublishStage, _: &Connection) -> Result<()> {
        if stage == PublishStage::Staged {
            return Err(miette!("injected fault after staging"));
        }
        Ok(())
    }

    fn fail_after_delete(stage: PublishStage, _: &Connection) -> Result<()> {
        if stage == PublishStage::DerivedDeleted {
            return Err(miette!("injected fault after derived delete"));
        }
        Ok(())
    }

    fn fail_cleanup(stage: PublishStage, _: &Connection) -> Result<()> {
        if stage == PublishStage::Committed {
            return Err(miette!("injected cleanup fault"));
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::after_staging(fail_at_staging as FaultHook, "after staging")]
    #[case::after_derived_delete(fail_after_delete as FaultHook, "after derived delete")]
    fn repair_pipeline__fault_before_commit__live_unchanged_backup_kept_retry_succeeds(
        #[case] fault: FaultHook,
        #[case] text: &str,
    ) {
        let fx = fixture();
        fx.write("src/new.rs", "pub fn new_fn() {}\n");
        fx.conn()
            .execute(
                "INSERT OR REPLACE INTO index_metadata (key, value) \
                 VALUES ('call_graph_built', ?1), ('call_graph_build_ms', '5')",
                [crate::index::call_graph::RESOLVE_RULES],
            )
            .expect("call graph state");
        crate::index::test_links::set_build_ms(&fx.conn(), 7).expect("links duration");
        let before = full_snapshot(&fx.conn());

        let err = run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(Some(fault)))
            .expect_err("injected fault must fail");
        let msg = err.to_string();
        assert!(msg.contains(text), "{msg}");
        assert!(msg.contains("live database is unchanged"), "{msg}");
        assert_eq!(full_snapshot(&fx.conn()), before, "live DB unchanged");
        assert!(fx.staging_dirs().is_empty(), "staging removed");
        let backups = fx.backups();
        assert_eq!(backups.len(), 1, "backup kept");
        assert!(
            msg.contains(&backups[0].display().to_string()),
            "error names the backup: {msg}"
        );

        let outcome = run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None))
            .expect("retry succeeds");
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
        assert!(symbol_names(&fx.conn()).contains(&"new_fn".to_string()));
        assert!(fx.staging_dirs().is_empty());
        // The publish changed symbols: the graph is incomplete, its duration stays.
        assert_eq!(
            crate::index::call_graph::call_graph_state(&fx.conn()).expect("state"),
            crate::index::call_graph::CallGraphState::Incomplete
        );
        assert_eq!(
            crate::index::call_graph::build_ms(&fx.conn()).expect("duration"),
            Some(5)
        );
        assert_eq!(
            crate::index::test_links::build_ms(&fx.conn()).expect("duration"),
            Some(7)
        );
    }

    #[test]
    fn repair_pipeline__concurrent_writer__fails_busy_live_unchanged_then_retry() {
        let fx = fixture();
        let before = full_snapshot(&fx.conn());
        let held = Arc::new(Barrier::new(2));
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let db = fx.db();
        let writer = {
            let held = Arc::clone(&held);
            std::thread::spawn(move || {
                let conn = Connection::open(&db).expect("writer");
                conn.execute_batch("BEGIN IMMEDIATE")
                    .expect("hold write lock");
                held.wait();
                let _ = release_rx.recv();
                conn.execute_batch("ROLLBACK").expect("release");
            })
        };
        held.wait();
        let err = run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None))
            .expect_err("writer lock must refuse the publish");
        let msg = err.to_string();
        assert!(msg.contains("busy"), "{msg}");
        assert!(msg.contains("live database is unchanged"), "{msg}");
        release_tx.send(()).expect("release writer");
        writer.join().expect("writer thread");
        assert_eq!(full_snapshot(&fx.conn()), before, "live DB unchanged");
        assert!(fx.staging_dirs().is_empty(), "staging removed");

        run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None))
            .expect("retry after the writer finished succeeds");
    }

    #[test]
    fn repair_pipeline__held_reader__commit_proceeds_reader_keeps_snapshot() {
        let fx = fixture();
        fx.write("src/new.rs", "pub fn new_fn() {}\n");
        let reader = fx.conn();
        reader.execute_batch("BEGIN").expect("reader tx");
        let old = symbol_names(&reader);
        assert!(!old.contains(&"new_fn".to_string()));

        run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None))
            .expect("a reader does not block the commit");

        assert_eq!(symbol_names(&reader), old, "reader keeps its snapshot");
        reader.execute_batch("COMMIT").expect("end reader");
        assert!(symbol_names(&reader).contains(&"new_fn".to_string()));
    }

    #[test]
    fn repair_pipeline__cleanup_fault_after_commit__success_with_warning() {
        let fx = fixture();
        fx.write("src/new.rs", "pub fn new_fn() {}\n");
        let outcome = run_repair_pipeline(
            &fx.layout,
            &Config::default(),
            &fast_opts(Some(fail_cleanup)),
        )
        .expect("commit is the success boundary");
        let leftovers = fx.staging_dirs();
        assert_eq!(leftovers.len(), 1, "staging left behind");
        assert_eq!(outcome.warnings.len(), 1);
        assert!(
            outcome.warnings[0].contains(&leftovers[0].display().to_string()),
            "warning names the leftover: {:?}",
            outcome.warnings
        );
        assert!(symbol_names(&fx.conn()).contains(&"new_fn".to_string()));
        // A retry still works with the leftover present (never reused).
        run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None)).expect("retry");
    }

    fn tamper_durable_row(stage: PublishStage, conn: &Connection) -> Result<()> {
        if stage == PublishStage::DerivedDeleted {
            conn.execute("UPDATE transactions SET summary = 'tampered'", [])
                .into_diagnostic()?;
        }
        Ok(())
    }

    fn tamper_durable_sequence(stage: PublishStage, conn: &Connection) -> Result<()> {
        if stage == PublishStage::DerivedDeleted {
            conn.execute(
                "UPDATE sqlite_sequence SET seq = seq + 100 WHERE name = 'ledger_entries'",
                [],
            )
            .into_diagnostic()?;
        }
        Ok(())
    }

    fn tamper_without_rowid(stage: PublishStage, conn: &Connection) -> Result<()> {
        if stage == PublishStage::DerivedDeleted {
            conn.execute("DELETE FROM change_evidence_names", [])
                .into_diagnostic()?;
        }
        Ok(())
    }

    fn tamper_schema(stage: PublishStage, conn: &Connection) -> Result<()> {
        if stage == PublishStage::DerivedDeleted {
            conn.execute_batch("CREATE INDEX probe_idx ON usage_counters(count);")
                .into_diagnostic()?;
        }
        Ok(())
    }

    fn bump_symbol_sequence(stage: PublishStage, conn: &Connection) -> Result<()> {
        if stage == PublishStage::DerivedDeleted {
            conn.execute(
                "UPDATE sqlite_sequence SET seq = seq + 1000 WHERE name = 'project_symbols'",
                [],
            )
            .into_diagnostic()?;
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::durable_row(tamper_durable_row as FaultHook, "table transactions")]
    #[case::durable_sequence(tamper_durable_sequence as FaultHook, "sqlite_sequence")]
    #[case::without_rowid(tamper_without_rowid as FaultHook, "table change_evidence_names")]
    #[case::schema_object(tamper_schema as FaultHook, "schema objects")]
    fn publish__preserved_data_changed__rolls_back(#[case] fault: FaultHook, #[case] named: &str) {
        let fx = fixture();
        let before = full_snapshot(&fx.conn());
        let err = run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(Some(fault)))
            .expect_err("digest mismatch must roll back");
        let msg = err.to_string();
        assert!(msg.contains("Preserved data changed"), "{msg}");
        assert!(msg.contains(named), "{msg}");
        assert_eq!(full_snapshot(&fx.conn()), before, "rolled back");
    }

    #[test]
    fn publish__project_symbols_sequence_changed__accepted() {
        let fx = fixture();
        run_repair_pipeline(
            &fx.layout,
            &Config::default(),
            &fast_opts(Some(bump_symbol_sequence)),
        )
        .expect("an index-owned sequence may change");
    }

    #[test]
    fn publish__mixed_table__referenced_ids_survive_and_no_id_reused() {
        let fx = fixture();
        let conn = fx.conn();
        let ids_before: BTreeMap<String, i64> = {
            let mut stmt = conn
                .prepare("SELECT file_path, id FROM project_files")
                .expect("ids");
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .expect("q")
                .collect::<rusqlite::Result<_>>()
                .expect("c")
        };
        let ci_row_before: String = conn
            .query_row(
                "SELECT id || '|' || file_path || '|' || language || '|' || content_hash || '|' || file_size || '|' || parse_status || '|' || last_indexed_at \
                 FROM project_files WHERE file_path = '.github/workflows/ci.yml'",
                [],
                |r| r.get(0),
            )
            .expect("ci row");
        drop(conn);
        std::fs::remove_file(fx.layout.root.join("src/old.rs")).expect("rm old.rs");
        fx.write("src/new.rs", "pub fn new_fn() {}\n");

        let outcome =
            run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None)).expect("repair");
        assert_eq!(outcome.report.tombstoned, 1, "{:?}", outcome.report);
        assert_eq!(outcome.report.kept_referenced, 1, "{:?}", outcome.report);

        let conn = fx.conn();
        let id_of = |p: &str| -> i64 {
            conn.query_row(
                "SELECT id FROM project_files WHERE file_path = ?1",
                [p],
                |r| r.get(0),
            )
            .expect("id")
        };
        let status_of = |p: &str| -> String {
            conn.query_row(
                "SELECT parse_status FROM project_files WHERE file_path = ?1",
                [p],
                |r| r.get(0),
            )
            .expect("status")
        };
        assert_eq!(id_of("src/keep.rs"), ids_before["src/keep.rs"]);
        assert_eq!(status_of("src/keep.rs"), "OK");
        assert_eq!(id_of("src/old.rs"), ids_before["src/old.rs"]);
        assert_eq!(status_of("src/old.rs"), "DELETED");
        let ci_row_after: String = conn
            .query_row(
                "SELECT id || '|' || file_path || '|' || language || '|' || content_hash || '|' || file_size || '|' || parse_status || '|' || last_indexed_at \
                 FROM project_files WHERE file_path = '.github/workflows/ci.yml'",
                [],
                |r| r.get(0),
            )
            .expect("ci row");
        assert_eq!(ci_row_after, ci_row_before, "enrichment row byte-identical");
        let new_id = id_of("src/new.rs");
        assert!(
            ids_before.values().all(|id| *id < new_id),
            "new id {new_id} above every pre-repair id {ids_before:?}"
        );
        let joined: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ci_outcome_history h JOIN project_files pf ON h.ci_file_id = pf.id",
                [],
                |r| r.get(0),
            )
            .expect("join");
        assert_eq!(joined, 3, "history join intact");
        let marker: String = conn
            .query_row(
                "SELECT value FROM index_metadata WHERE key = ?1",
                [GRAPH_REFRESH_REQUIRED_KEY],
                |r| r.get(0),
            )
            .expect("graph marker");
        assert!(!marker.is_empty());
    }

    fn max_file_id(conn: &Connection) -> i64 {
        conn.query_row("SELECT MAX(id) FROM project_files", [], |r| r.get(0))
            .expect("max id")
    }

    /// Round 2 P1: a history row whose file record is already missing keeps
    /// its id reserved; a new file never inherits it. Round 3: also when the
    /// history table's name is spelled in another case.
    #[rstest::rstest]
    fn publish__dangling_history_id__never_reassigned_mapping_unchanged(
        #[values(false, true)] case_variant: bool,
    ) {
        let fx = fixture();
        let conn = fx.conn();
        conn.execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("allow a dangling reference");
        if case_variant {
            conn.execute_batch(
                "ALTER TABLE ci_outcome_history RENAME TO ci_outcome_history_tmp;
                 ALTER TABLE ci_outcome_history_tmp RENAME TO CI_OUTCOME_HISTORY;",
            )
            .expect("case-variant history table");
        }
        let dangling = max_file_id(&conn) + 1;
        conn.execute(
            "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
             SELECT MIN(id), ?1, 'dangling-job', 'gha', 'pass', 'abc' FROM embeddings",
            [dangling],
        )
        .expect("dangling history row");
        drop(conn);
        fx.write("src/new.rs", "pub fn new_fn() {}\n");

        run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None)).expect("repair");

        let conn = fx.conn();
        let taken: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM project_files WHERE id = ?1",
                [dangling],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(taken, 0, "dangling id {dangling} must stay unassigned");
        let new_id: i64 = conn
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src/new.rs'",
                [],
                |r| r.get(0),
            )
            .expect("new file");
        assert!(
            new_id > dangling,
            "new id {new_id} above dangling {dangling}"
        );
        let joined: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ci_outcome_history h JOIN project_files pf ON h.ci_file_id = pf.id \
                 WHERE h.job_name = 'dangling-job'",
                [],
                |r| r.get(0),
            )
            .expect("join");
        assert_eq!(joined, 0, "dangling history stays unlinked");
        drop(conn);
        assert_next_insert_keeps_history(&fx, dangling);
    }

    /// The next ordinary file insert (the real indexer helper) must not take
    /// a dangling id, and the history id-to-path mapping must not change.
    fn assert_next_insert_keeps_history(fx: &Fx, dangling: i64) {
        let conn = fx.conn();
        let inv = inventory(&conn).expect("inventory");
        let before = history_file_map(&conn, &inv).expect("history map");
        crate::index::rows::upsert_file_row(
            &conn,
            &crate::index::types::ProjectFile {
                id: None,
                file_path: "src/after_repair.rs".to_string(),
                language: Some("Rust".to_string()),
                content_hash: Some("h".to_string()),
                git_blob_oid: None,
                file_size: Some(1),
                mtime_ns: None,
                parser_version: "1".to_string(),
                parse_status: "OK".to_string(),
                last_indexed_at: "2026-12-05T00:00:00Z".to_string(),
            },
        )
        .expect("ordinary insert");
        let new_id: i64 = conn
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src/after_repair.rs'",
                [],
                |r| r.get(0),
            )
            .expect("inserted id");
        assert_ne!(
            new_id, dangling,
            "the next insert took dangling id {dangling}"
        );
        assert_eq!(
            history_file_map(&conn, &inv).expect("history map"),
            before,
            "history mapping unchanged by the next insert"
        );
        assert_eq!(
            before.get(&dangling),
            Some(&None),
            "dangling id still missing"
        );
    }

    /// Round 4 P2: history points at a missing id D below the highest file
    /// row, and that top row is unreferenced and removed. Repair keeps the
    /// highest row as a tombstone so the next insert cannot take D.
    #[test]
    fn publish__dangling_below_removed_top_row__next_insert_never_takes_it() {
        let fx = fixture();
        let conn = fx.conn();
        conn.execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("allow a dangling reference");
        let dangling = max_file_id(&conn) + 1;
        conn.execute(
            "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
             SELECT MIN(id), ?1, 'dangling-job', 'gha', 'pass', 'abc' FROM embeddings",
            [dangling],
        )
        .expect("dangling history row");
        conn.execute(
            "INSERT INTO project_files (id, file_path, language, content_hash, file_size, parser_version, parse_status, last_indexed_at) \
             VALUES (?1, 'src/top.rs', 'Rust', 'h', 1, '1', 'OK', '2026-01-01T00:00:00Z')",
            [dangling + 1],
        )
        .expect("unreferenced top row (file not on disk)");
        drop(conn);

        run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None)).expect("repair");

        let top_status: String = fx
            .conn()
            .query_row(
                "SELECT parse_status FROM project_files WHERE id = ?1",
                [dangling + 1],
                |r| r.get(0),
            )
            .expect("top row kept as the id high-water mark");
        assert_eq!(top_status, "DELETED");
        assert_next_insert_keeps_history(&fx, dangling);
    }

    /// Round 4 P2: no row can hold the id high-water mark above a dangling
    /// reference (no new file, no higher row): refuse, naming the id.
    #[test]
    fn publish__dangling_above_every_row_no_new_file__refused_unchanged() {
        let fx = fixture();
        let conn = fx.conn();
        conn.execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("allow a dangling reference");
        let dangling = max_file_id(&conn) + 1;
        conn.execute(
            "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
             SELECT MIN(id), ?1, 'dangling-job', 'gha', 'pass', 'abc' FROM embeddings",
            [dangling],
        )
        .expect("dangling history row");
        let before = full_snapshot(&conn);
        drop(conn);

        let err = run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None))
            .expect_err("must refuse");
        let text = err.to_string();
        assert!(text.contains(&dangling.to_string()), "{text}");
        assert!(text.contains("missing file record"), "{text}");
        assert_eq!(full_snapshot(&fx.conn()), before, "nothing changed");
    }

    /// Writes to the live database from a second connection while the
    /// repair's backup window is open.
    fn change_source_during_backup(stage: PublishStage, source: &Connection) -> Result<()> {
        if stage == PublishStage::BackupCopied {
            let path = source
                .path()
                .ok_or_else(|| miette!("source has no path"))?
                .to_string();
            let writer = Connection::open(&path).into_diagnostic()?;
            writer
                .execute(
                    "INSERT INTO usage_counters (command_name, count) VALUES ('during_backup', 1)",
                    [],
                )
                .into_diagnostic()?;
        }
        Ok(())
    }

    /// Round 4 P3: a change to a cold source during the backup window makes
    /// the repair refuse publication and remove only its own backup.
    #[test]
    fn repair_pipeline__cold_source_changed_during_backup__refused_own_backup_removed() {
        let fx = fixture();
        let decoy = fx.state().join("ledger.db.1.bak");
        std::fs::write(&decoy, b"earlier receipt").expect("decoy backup");
        let files_before = full_snapshot(&fx.conn());

        let err = run_repair_pipeline(
            &fx.layout,
            &Config::default(),
            &fast_opts(Some(change_source_during_backup)),
        )
        .expect_err("must refuse");
        assert!(
            err.to_string()
                .contains("changed while the backup was being taken"),
            "{err}"
        );
        assert_eq!(fx.backups(), vec![decoy.clone()], "only the decoy remains");
        assert_eq!(std::fs::read(&decoy).expect("decoy"), b"earlier receipt");
        let conn = fx.conn();
        let marker: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM index_metadata WHERE key = ?1",
                [GRAPH_REFRESH_REQUIRED_KEY],
                |r| r.get(0),
            )
            .expect("marker");
        assert_eq!(marker, 0, "nothing was published");
        let injected: i64 = conn
            .query_row(
                "SELECT count FROM usage_counters WHERE command_name = 'during_backup'",
                [],
                |r| r.get(0),
            )
            .expect("the concurrent writer's row survives");
        assert_eq!(injected, 1, "the concurrent writer's row is intact");
        // Remove only that row, then every remaining row must match.
        conn.execute(
            "DELETE FROM usage_counters WHERE command_name = 'during_backup'",
            [],
        )
        .expect("drop the injected row for comparison");
        assert_eq!(
            full_snapshot(&conn),
            files_before,
            "all other rows unchanged"
        );
    }

    /// Round 2 P3: id exhaustion is a diagnostic, never a panic or wrap.
    #[test]
    fn publish__file_id_space_exhausted__diagnostic_and_rollback() {
        let fx = fixture();
        let conn = fx.conn();
        conn.execute(
            "INSERT INTO project_files (id, file_path, language, content_hash, file_size, parser_version, parse_status, last_indexed_at) \
             VALUES (?1, 'zz/huge.rs', 'Rust', 'h', 1, '1', 'OK', '2026-01-01T00:00:00Z')",
            [i64::MAX],
        )
        .expect("max id row");
        let before = full_snapshot(&conn);
        drop(conn);
        fx.write("src/new.rs", "pub fn new_fn() {}\n");
        let err = run_repair_pipeline(&fx.layout, &Config::default(), &fast_opts(None))
            .expect_err("no id above i64::MAX");
        assert!(err.to_string().contains("file id space"), "{err}");
        assert_eq!(full_snapshot(&fx.conn()), before, "rolled back");
    }

    /// Simulates a backup that read the live database and then failed.
    fn fail_before_backup(stage: PublishStage, live: &Connection) -> Result<()> {
        if stage == PublishStage::BeforeBackup {
            let _: i64 = live
                .query_row("SELECT COUNT(*) FROM usage_counters", [], |r| r.get(0))
                .into_diagnostic()?;
            return Err(miette!("injected backup failure"));
        }
        Ok(())
    }

    fn file_bytes(path: &Path) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }

    /// Round 2 P1: nothing opened before the backup may checkpoint the live
    /// WAL on close. Builds a hot WAL (committed frames, no open connection).
    #[test]
    fn repair_pipeline__backup_fails__no_checkpoint_live_files_identical() {
        let fx = fixture();
        let db = fx.db();
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        let shm = PathBuf::from(format!("{}-shm", db.display()));
        let keep = fx.state().join("hot-copy");
        std::fs::create_dir_all(&keep).expect("copy dir");
        {
            let writer = fx.conn();
            writer
                .execute_batch("PRAGMA wal_autocheckpoint = 0;")
                .expect("no autocheckpoint");
            writer
                .execute(
                    "INSERT INTO usage_counters (command_name, count) VALUES ('wal_only', 1)",
                    [],
                )
                .expect("wal row");
            for (src, name) in [(&db, "db"), (&wal, "wal"), (&shm, "shm")] {
                std::fs::copy(src, keep.join(name)).expect("copy hot file");
            }
        }
        for (dst, name) in [(&db, "db"), (&wal, "wal"), (&shm, "shm")] {
            std::fs::copy(keep.join(name), dst).expect("restore hot file");
        }
        std::fs::remove_dir_all(&keep).expect("rm copy dir");
        let before = (file_bytes(&db), file_bytes(&wal), file_bytes(&shm));
        assert!(
            before.1.as_ref().is_some_and(|w| !w.is_empty()),
            "fixture must hold committed WAL frames"
        );

        let err = run_repair_pipeline(
            &fx.layout,
            &Config::default(),
            &fast_opts(Some(fail_before_backup)),
        )
        .expect_err("injected failure");
        assert!(err.to_string().contains("injected backup failure"), "{err}");
        let after = (file_bytes(&db), file_bytes(&wal), file_bytes(&shm));
        assert!(
            before.0 == after.0,
            "live db byte-identical (no checkpoint)"
        );
        assert!(
            before.1 == after.1,
            "live -wal byte-identical (frames kept)"
        );
        // `-shm` is SQLite's transient WAL index: any reader updates its read
        // marks, and it is rebuilt from the WAL. It holds no durable data.
        assert!(fx.backups().is_empty(), "no backup was taken");
    }

    /// Every file under `dir` (relative name -> bytes).
    fn dir_snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).expect("read dir").flatten() {
                let path = entry.path();
                let rel = path
                    .strip_prefix(dir)
                    .expect("under dir")
                    .to_string_lossy()
                    .into_owned();
                if path.is_dir() {
                    out.insert(format!("{rel}/"), Vec::new());
                    stack.push(path);
                } else {
                    out.insert(rel, std::fs::read(&path).expect("read file"));
                }
            }
        }
        out
    }

    /// Round 3 P2: on a cold WAL-mode database (no -wal/-shm) a backup that
    /// reads the source and then fails leaves the state directory exactly as
    /// it was: no companion file, no backup, no byte changed.
    #[test]
    fn repair_pipeline__cold_wal_backup_fails__state_dir_unchanged() {
        let fx = fixture();
        let journal: String = fx
            .conn()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("journal mode");
        assert_eq!(journal.to_ascii_lowercase(), "wal", "fixture is WAL mode");
        let state = fx.state();
        let before = dir_snapshot(&state);
        assert!(
            !before.contains_key("ledger.db-wal") && !before.contains_key("ledger.db-shm"),
            "fixture must be cold: {:?}",
            before.keys().collect::<Vec<_>>()
        );

        let err = run_repair_pipeline(
            &fx.layout,
            &Config::default(),
            &fast_opts(Some(fail_before_backup)),
        )
        .expect_err("injected failure");
        assert!(err.to_string().contains("injected backup failure"), "{err}");
        let after = dir_snapshot(&state);
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>(),
            "directory listing unchanged"
        );
        assert!(before == after, "every file byte-identical");
    }
}
