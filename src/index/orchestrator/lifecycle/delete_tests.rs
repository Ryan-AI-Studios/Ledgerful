//! 0628: the incremental deletion phase is one transaction (fault-injection tests).
//!
//! Every fixture is generated in a `tempfile` directory; nothing here opens a
//! real `.ledgerful`. The fault is a connection-local `TEMP` trigger that
//! raises inside the statement it guards, so these tests need no production
//! seam and run unchanged on the code before and after the fix. A fault is not
//! a process kill: these tests prove the deletion writes are one
//! all-or-nothing unit and that the state survives a reopen; crash recovery of
//! the journal is SQLite's guarantee.

use super::*;
use crate::config::model::Config;
use crate::index::bindings::FileBinding;
use camino::Utf8PathBuf;
use rusqlite::Connection;
use rusqlite::types::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

const FAULT: &str = "zz_fault_0628";

// ---- helpers -------------------------------------------------------------------

/// On-disk ledger in its own tempdir (`StorageManager::init`: WAL, foreign keys on).
fn disk_indexer(repo: &Path, db_dir: &Path) -> ProjectIndexer {
    let storage = StorageManager::init(&db_dir.join("ledger.db")).expect("storage");
    let root = Utf8PathBuf::from_path_buf(repo.to_path_buf()).expect("utf8 repo");
    ProjectIndexer::new(storage, root, Config::default())
}

fn write(repo: &Path, rel: &str, body: &str) {
    let full = repo.join(rel);
    std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
    std::fs::write(full, body).expect("write");
}

fn foreign_keys(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .expect("PRAGMA foreign_keys")
}

fn body(name: &str) -> String {
    format!(
        "pub fn {name}_one() -> u32 {{\n    1\n}}\n\npub fn {name}_two() -> u32 {{\n    2\n}}\n"
    )
}

/// A three-file repo, fully indexed, with dependents seeded on `seeded` files.
fn fixture(seeded: &[&str]) -> (tempfile::TempDir, tempfile::TempDir, ProjectIndexer) {
    let repo = tempfile::tempdir().expect("repo");
    write(repo.path(), "src/a.rs", &body("a"));
    write(repo.path(), "src/b.rs", &body("b"));
    write(repo.path(), "src/c.rs", &body("c"));
    let db = tempfile::tempdir().expect("db");
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("full index");
    for path in seeded {
        seed_dependents(&indexer, path);
    }
    assert_eq!(
        foreign_keys(indexer.storage.get_connection()),
        1,
        "the indexer connection runs with foreign keys on"
    );
    (repo, db, indexer)
}

fn file_id(indexer: &ProjectIndexer, path: &str) -> i64 {
    indexer
        .storage
        .get_connection()
        .query_row(
            "SELECT id FROM project_files WHERE file_path = ?1",
            [path],
            |r| r.get(0),
        )
        .expect("file id")
}

/// Seeds `api_routes`, `test_mapping` and `file_bindings` rows tied to the file
/// at `path` (its own symbol and file id, never `LIMIT 1` over the table).
fn seed_dependents(indexer: &ProjectIndexer, path: &str) {
    let conn = indexer.storage.get_connection();
    let file = file_id(indexer, path);
    let sym: i64 = conn
        .query_row(
            "SELECT id FROM project_symbols WHERE file_id = ?1 ORDER BY id LIMIT 1",
            [file],
            |r| r.get(0),
        )
        .expect("a symbol of the seeded file");
    conn.execute(
        "INSERT INTO api_routes (method, path_pattern, handler_symbol_id, handler_file_id, framework, last_indexed_at) \
         VALUES ('GET', '/x', ?1, ?2, 'axum', 'now')",
        [sym, file],
    )
    .expect("api route");
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_file_id, last_indexed_at) VALUES (?1, ?2, ?2, 'now')",
        [sym, file],
    )
    .expect("test mapping");
    conn.execute(
        "INSERT INTO route_mounts (file_id, module, name) VALUES (?1, './x', 'default')",
        [file],
    )
    .expect("route mount");
    row_helpers::replace_file_bindings(
        conn,
        file,
        &[FileBinding {
            bound_name: "HashMap".to_string(),
            source_path: "std::collections::HashMap".to_string(),
            binding_kind: "use".to_string(),
            is_enumerable: true,
            is_local: false,
        }],
    )
    .expect("file binding");
}

/// Count of `api_routes`, `test_mapping` and `file_bindings` rows tied to `path`.
fn dependent_rows(indexer: &ProjectIndexer, path: &str) -> i64 {
    let conn = indexer.storage.get_connection();
    let id = file_id(indexer, path);
    let count = |sql: &str| -> i64 { conn.query_row(sql, [id], |r| r.get(0)).expect("count") };
    count("SELECT COUNT(*) FROM api_routes WHERE handler_file_id = ?1")
        + count("SELECT COUNT(*) FROM route_mounts WHERE file_id = ?1")
        + count("SELECT COUNT(*) FROM test_mapping WHERE test_file_id = ?1 OR tested_file_id = ?1")
        + count("SELECT COUNT(*) FROM file_bindings WHERE file_id = ?1")
}

fn row_cells(r: &rusqlite::Row<'_>, columns: usize, tag: &str) -> rusqlite::Result<String> {
    let mut cells: Vec<Value> = Vec::with_capacity(columns);
    for i in 0..columns {
        cells.push(r.get::<_, Value>(i)?);
    }
    Ok(format!("{tag} {cells:?}"))
}

fn render_rows(conn: &Connection, sql: &str, param: Option<i64>, tag: &str) -> Vec<String> {
    let mut stmt = conn.prepare(sql).expect("prepare dump");
    let columns = stmt.column_count();
    match param {
        Some(p) => stmt
            .query_map([p], |r| row_cells(r, columns, tag))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows"),
        None => stmt
            .query_map([], |r| row_cells(r, columns, tag))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows"),
    }
}

/// Full row contents of every table `full_index` clears, each table's rows
/// rendered and sorted in Rust (no `ORDER BY` assumption).
fn dump_tables(indexer: &ProjectIndexer) -> Vec<(&'static str, Vec<String>)> {
    let conn = indexer.storage.get_connection();
    CLEARED_BY_FULL_INDEX
        .iter()
        .map(|table| {
            let mut rows = render_rows(conn, &format!("SELECT * FROM {table}"), None, table);
            rows.sort();
            (*table, rows)
        })
        .collect()
}

/// Full rows of the symbols and seeded dependents tied to one file id, sorted.
fn rows_of_file(indexer: &ProjectIndexer, file: i64) -> Vec<String> {
    let conn = indexer.storage.get_connection();
    let mut out = Vec::new();
    for (tag, sql) in [
        (
            "project_symbols",
            "SELECT * FROM project_symbols WHERE file_id = ?1",
        ),
        (
            "api_routes",
            "SELECT * FROM api_routes WHERE handler_file_id = ?1",
        ),
        (
            "route_mounts",
            "SELECT * FROM route_mounts WHERE file_id = ?1",
        ),
        (
            "test_mapping",
            "SELECT * FROM test_mapping WHERE test_file_id = ?1 OR tested_file_id = ?1",
        ),
        (
            "file_bindings",
            "SELECT * FROM file_bindings WHERE file_id = ?1",
        ),
    ] {
        out.extend(render_rows(conn, sql, Some(file), tag));
    }
    out.sort();
    out
}

fn status_of(indexer: &ProjectIndexer, path: &str) -> String {
    indexer
        .storage
        .get_connection()
        .query_row(
            "SELECT parse_status FROM project_files WHERE file_path = ?1",
            [path],
            |r| r.get(0),
        )
        .expect("status")
}

type Inventory = (
    BTreeSet<(String, String, Option<String>)>,
    BTreeSet<(String, String, String, Option<i64>)>,
);

/// Semantic inventory (no ids, no timestamps), as `lifecycle.rs` tests use.
fn inventory(indexer: &ProjectIndexer) -> Inventory {
    let conn = indexer.storage.get_connection();
    let mut stmt = conn
        .prepare("SELECT file_path, parse_status, content_hash FROM project_files WHERE parse_status != 'DELETED'")
        .expect("files");
    let files = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("files")
        .collect::<Result<_, _>>()
        .expect("files");
    let mut stmt = conn
        .prepare(
            "SELECT pf.file_path, ps.qualified_name, ps.symbol_kind, ps.line_start \
             FROM project_symbols ps JOIN project_files pf ON pf.id = ps.file_id",
        )
        .expect("symbols");
    let symbols = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .expect("symbols")
        .collect::<Result<_, _>>()
        .expect("symbols");
    (files, symbols)
}

fn clean_inventory(repo: &Path) -> Inventory {
    let db = tempfile::tempdir().expect("db");
    let mut indexer = disk_indexer(repo, db.path());
    full_index(&mut indexer).expect("clean build");
    inventory(&indexer)
}

fn file_symbols(indexer: &ProjectIndexer, path: &str) -> BTreeSet<(String, String, Option<i64>)> {
    inventory(indexer)
        .1
        .into_iter()
        .filter(|(p, ..)| p == path)
        .map(|(_, name, kind, line)| (name, kind, line))
        .collect()
}

fn install_fault(indexer: &ProjectIndexer, trigger_sql: &str) {
    indexer
        .storage
        .get_connection()
        .execute_batch(trigger_sql)
        .expect("install TEMP trigger");
}

fn fault_text<T: std::fmt::Debug>(id: &str, result: &Result<T>) -> String {
    match result {
        Ok(v) => panic!("{id}: the run must fail on the injected fault, it returned Ok({v:?})"),
        Err(e) => format!("{e:?}"),
    }
}

fn tombstone_fault(extra: &str) -> String {
    format!(
        "CREATE TEMP TRIGGER zz_f1 BEFORE UPDATE ON main.project_files \
         WHEN NEW.parse_status = 'DELETED'{extra} BEGIN SELECT RAISE(ABORT, '{FAULT}'); END;"
    )
}

// ---- tests (C1: red on the unfixed code except D3 and D7) -------------------------

#[test]
fn d1a_fault_at_tombstone_leaves_state_unchanged() {
    let (repo, _db, mut indexer) = fixture(&["src/a.rs", "src/b.rs"]);
    let s0 = dump_tables(&indexer);
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    install_fault(&indexer, &tombstone_fault(""));
    let result = incremental_index(&mut indexer);
    assert!(result.is_err(), "d1a: the run must fail");
    let text = fault_text("d1a", &result);
    assert!(
        text.contains(FAULT),
        "d1a: the failure must be the injected fault, got: {text}"
    );
    assert!(
        dump_tables(&indexer) == s0,
        "d1a: state after the fault must equal S0"
    );
}

#[test]
fn d1b_restored_file_after_reopen_has_its_symbols() {
    let (repo, db, mut indexer) = fixture(&["src/a.rs", "src/b.rs"]);
    let before = file_symbols(&indexer, "src/b.rs");
    assert!(!before.is_empty(), "d1b: the fixture file has symbols");
    let bytes = std::fs::read(repo.path().join("src/b.rs")).expect("read b");
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    install_fault(&indexer, &tombstone_fault(""));
    let result = incremental_index(&mut indexer);
    assert!(result.is_err(), "d1b: the run must fail");
    let text = fault_text("d1b", &result);
    assert!(
        text.contains(FAULT),
        "d1b: the failure must be the injected fault, got: {text}"
    );
    drop(indexer);

    let mut reopened = disk_indexer(repo.path(), db.path());
    std::fs::write(repo.path().join("src/b.rs"), &bytes).expect("restore b");
    incremental_index(&mut reopened).expect("incremental after restore");
    assert_eq!(
        file_symbols(&reopened, "src/b.rs"),
        before,
        "d1b: restored file must have its S0 symbols"
    );
    assert!(
        inventory(&reopened) == clean_inventory(repo.path()),
        "d1b: inventory must equal a clean build"
    );
}

#[test]
fn d2_fault_between_dependent_deletes_leaves_state_unchanged() {
    let (repo, _db, mut indexer) = fixture(&["src/a.rs", "src/b.rs"]);
    assert!(
        dependent_rows(&indexer, "src/b.rs") > 0,
        "d2: the deleted file must have dependents before the fault"
    );
    let s0 = dump_tables(&indexer);
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    install_fault(
        &indexer,
        &format!(
            "CREATE TEMP TRIGGER zz_f2 BEFORE DELETE ON main.project_symbols \
             BEGIN SELECT RAISE(ABORT, '{FAULT}'); END;"
        ),
    );
    let result = incremental_index(&mut indexer);
    assert!(result.is_err(), "d2: the run must fail");
    let text = fault_text("d2", &result);
    assert!(
        text.contains(FAULT),
        "d2: the failure must be the injected fault, got: {text}"
    );
    assert!(
        dump_tables(&indexer) == s0,
        "d2: state after the mid-sequence fault must equal S0"
    );
}

#[test]
fn d3_unfaulted_delete_tombstones_and_removes_rows() {
    let (repo, _db, mut indexer) = fixture(&["src/a.rs", "src/b.rs"]);
    assert!(
        dependent_rows(&indexer, "src/b.rs") > 0,
        "d3: the deleted file must have dependents"
    );
    let b_id = file_id(&indexer, "src/b.rs");
    let a_id = file_id(&indexer, "src/a.rs");
    let sibling_before = rows_of_file(&indexer, a_id);
    assert!(!sibling_before.is_empty(), "d3: the sibling has rows");
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    incremental_index(&mut indexer).expect("incremental");
    assert_eq!(
        status_of(&indexer, "src/b.rs"),
        "DELETED",
        "d3: the row is tombstoned"
    );
    assert!(
        rows_of_file(&indexer, b_id).is_empty(),
        "d3: symbols and dependents of the deleted file are gone"
    );
    assert!(
        rows_of_file(&indexer, a_id) == sibling_before,
        "d3: the sibling's rows are untouched"
    );
}

#[test]
fn d4_fault_on_second_deleted_file_leaves_both_unchanged() {
    let (repo, _db, mut indexer) = fixture(&["src/a.rs", "src/b.rs", "src/c.rs"]);
    let s0 = dump_tables(&indexer);
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    std::fs::remove_file(repo.path().join("src/c.rs")).expect("delete c");
    install_fault(
        &indexer,
        &tombstone_fault(" AND NEW.file_path = 'src/c.rs'"),
    );
    let result = incremental_index(&mut indexer);
    assert!(result.is_err(), "d4: the run must fail");
    let text = fault_text("d4", &result);
    assert!(
        text.contains(FAULT),
        "d4: the failure must be the injected fault, got: {text}"
    );
    assert!(
        dump_tables(&indexer) == s0,
        "d4: both deleted files must be unchanged after the fault"
    );
}

#[test]
fn d7_writer_contention_fails_cleanly_and_recovers() {
    let (repo, db, mut indexer) = fixture(&["src/a.rs", "src/b.rs"]);
    assert!(
        dependent_rows(&indexer, "src/b.rs") > 0,
        "d7: the deleted file must have dependents"
    );
    let s0 = dump_tables(&indexer);
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    let blocker = Connection::open(db.path().join("ledger.db")).expect("blocker");
    blocker
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("blocker takes the write lock");
    indexer
        .storage
        .get_connection()
        .busy_timeout(Duration::ZERO)
        .expect("busy timeout zero");
    let result = incremental_index(&mut indexer);
    assert!(
        result.is_err(),
        "d7: the run must fail while another writer holds the lock"
    );
    let text = fault_text("d7", &result).to_lowercase();
    assert!(
        text.contains("locked"),
        "d7: contention must surface as a lock error, got: {text}"
    );
    assert!(
        dump_tables(&indexer) == s0,
        "d7: a refused run must change nothing"
    );
    blocker
        .execute_batch("ROLLBACK;")
        .expect("blocker rollback");
    drop(blocker);
    indexer
        .storage
        .get_connection()
        .busy_timeout(Duration::from_secs(5))
        .expect("busy timeout restored");
    incremental_index(&mut indexer).expect("d7: the run must succeed once the writer is gone");
    assert_eq!(
        status_of(&indexer, "src/b.rs"),
        "DELETED",
        "d7: the run must succeed once the writer is gone"
    );
    assert!(
        file_symbols(&indexer, "src/b.rs").is_empty(),
        "d7: the deleted file has no symbols"
    );
}

// ---- C2: revalidation under the writer lock (green-after-only) --------------------

/// The discovery snapshot of `paths`, as `incremental_index_with` builds it.
fn candidates_for<'a>(existing: &'a [ProjectFile], paths: &[&str]) -> Vec<&'a ProjectFile> {
    paths
        .iter()
        .map(|p| {
            existing
                .iter()
                .find(|seen| seen.file_path == *p)
                .expect("candidate in snapshot")
        })
        .collect()
}

/// A second connection on the same ledger: another writer, no thread, no sleep.
fn other_writer(db: &Path, sql: &str) {
    let conn = Connection::open(db.join("ledger.db")).expect("second connection");
    conn.execute_batch(sql).expect("other writer");
}

fn assert_purged(indexer: &ProjectIndexer, path: &str, file: i64, label: &str) {
    assert_eq!(
        status_of(indexer, path),
        "DELETED",
        "{label}: {path} must be tombstoned"
    );
    assert!(
        rows_of_file(indexer, file).is_empty(),
        "{label}: {path} must have no symbols and no dependents"
    );
}

#[test]
fn d5_candidate_changed_by_another_writer_is_not_deleted() {
    let (repo, db, mut indexer) = fixture(&["src/b.rs", "src/c.rs"]);
    let b_id = file_id(&indexer, "src/b.rs");
    let c_id = file_id(&indexer, "src/c.rs");
    let b_rows = rows_of_file(&indexer, b_id);
    let b_status = status_of(&indexer, "src/b.rs");
    assert!(
        dependent_rows(&indexer, "src/b.rs") > 0,
        "d5: src/b.rs must have dependents"
    );
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    std::fs::remove_file(repo.path().join("src/c.rs")).expect("delete c");
    let snapshot = load_existing_files(&indexer.storage).expect("existing files");
    let candidates = candidates_for(&snapshot, &["src/b.rs", "src/c.rs"]);
    other_writer(
        db.path(),
        "UPDATE project_files SET last_indexed_at = 'zz_other_writer_0628' WHERE file_path = 'src/b.rs';",
    );
    let removed = remove_deleted_files(&mut indexer, &candidates).expect("d5: deletion");
    assert_eq!(removed, 1, "d5: only the unchanged candidate is removed");
    assert_purged(&indexer, "src/c.rs", c_id, "d5");
    assert_eq!(
        status_of(&indexer, "src/b.rs"),
        b_status,
        "d5: the changed candidate keeps its status"
    );
    assert!(
        rows_of_file(&indexer, b_id) == b_rows,
        "d5: the changed candidate keeps its symbols and dependents"
    );
}

#[test]
fn d6_candidate_already_tombstoned_by_another_writer_is_skipped() {
    let (repo, db, mut indexer) = fixture(&["src/b.rs", "src/c.rs"]);
    let b_id = file_id(&indexer, "src/b.rs");
    let c_id = file_id(&indexer, "src/c.rs");
    let b_rows = rows_of_file(&indexer, b_id);
    assert!(!b_rows.is_empty(), "d6: src/b.rs must have rows");
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    std::fs::remove_file(repo.path().join("src/c.rs")).expect("delete c");
    let snapshot = load_existing_files(&indexer.storage).expect("existing files");
    let candidates = candidates_for(&snapshot, &["src/b.rs", "src/c.rs"]);
    other_writer(
        db.path(),
        "UPDATE project_files SET parse_status = 'DELETED' WHERE file_path = 'src/b.rs';",
    );
    let removed = remove_deleted_files(&mut indexer, &candidates).expect("d6: deletion");
    assert_eq!(removed, 1, "d6: the tombstoned candidate is skipped");
    assert_purged(&indexer, "src/c.rs", c_id, "d6");
    assert!(
        rows_of_file(&indexer, b_id) == b_rows,
        "d6: the other writer owns the cleanup of the tombstoned row"
    );
}

#[test]
fn d8_replacement_row_with_same_hash_and_timestamp_is_not_deleted() {
    let (repo, db, mut indexer) = fixture(&["src/b.rs", "src/c.rs"]);
    let b_id = file_id(&indexer, "src/b.rs");
    let c_id = file_id(&indexer, "src/c.rs");
    let b_before = rows_of_file(&indexer, b_id);
    let c_before = rows_of_file(&indexer, c_id);
    assert!(
        !b_before.is_empty() && !c_before.is_empty(),
        "d8: both files must have rows before the call"
    );
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    std::fs::remove_file(repo.path().join("src/c.rs")).expect("delete c");
    let snapshot = load_existing_files(&indexer.storage).expect("existing files");
    let candidates = candidates_for(&snapshot, &["src/b.rs", "src/c.rs"]);
    other_writer(
        db.path(),
        "PRAGMA foreign_keys = OFF; UPDATE project_files SET id = id + 1000000 WHERE file_path = 'src/b.rs';",
    );
    let removed = remove_deleted_files(&mut indexer, &candidates).expect("d8: deletion");
    assert_eq!(removed, 1, "d8: only src/c.rs is removed");
    assert!(
        rows_of_file(&indexer, b_id) == b_before,
        "d8: the rows of the original src/b.rs id must be untouched"
    );
    assert_eq!(
        status_of(&indexer, "src/b.rs"),
        "OK",
        "d8: the replacement row keeps its status"
    );
    assert_eq!(
        file_id(&indexer, "src/b.rs"),
        b_id + 1_000_000,
        "d8: the replacement row keeps its new id"
    );
    assert!(
        rows_of_file(&indexer, c_id).is_empty(),
        "d8: src/c.rs must have no symbols and no dependents"
    );
    assert_eq!(
        status_of(&indexer, "src/c.rs"),
        "DELETED",
        "d8: src/c.rs must be tombstoned"
    );
}

#[test]
fn d9_candidate_with_a_different_status_is_not_deleted() {
    let (repo, db, mut indexer) = fixture(&["src/b.rs", "src/c.rs"]);
    let b_id = file_id(&indexer, "src/b.rs");
    let c_id = file_id(&indexer, "src/c.rs");
    let b_rows = rows_of_file(&indexer, b_id);
    assert!(!b_rows.is_empty(), "d9: src/b.rs must have rows");
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    std::fs::remove_file(repo.path().join("src/c.rs")).expect("delete c");
    let snapshot = load_existing_files(&indexer.storage).expect("existing files");
    let candidates = candidates_for(&snapshot, &["src/b.rs", "src/c.rs"]);
    other_writer(
        db.path(),
        "UPDATE project_files SET parse_status = 'zz_status_0628' WHERE file_path = 'src/b.rs';",
    );
    let removed = remove_deleted_files(&mut indexer, &candidates).expect("d9: deletion");
    assert_eq!(
        removed, 1,
        "d9: the candidate with another status is skipped"
    );
    assert_purged(&indexer, "src/c.rs", c_id, "d9");
    assert_eq!(
        status_of(&indexer, "src/b.rs"),
        "zz_status_0628",
        "d9: src/b.rs keeps the other writer's status"
    );
    assert!(
        rows_of_file(&indexer, b_id) == b_rows,
        "d9: src/b.rs keeps all its rows"
    );
}

// ---- d10: another writer between discovery and the snapshot ----------------------

/// Clears the `AFTER_DISCOVERY` seam when dropped.
struct AfterDiscovery;

impl Drop for AfterDiscovery {
    fn drop(&mut self) {
        AFTER_DISCOVERY.with(|hook| {
            hook.borrow_mut().take();
        });
    }
}

fn after_discovery_hook(hook: impl FnMut() + 'static) -> AfterDiscovery {
    AFTER_DISCOVERY.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(hook));
    });
    AfterDiscovery
}

#[test]
fn d10_row_indexed_by_watch_after_discovery_is_not_deleted() {
    let (repo, db, mut indexer) = fixture(&["src/b.rs"]);
    let b_id = file_id(&indexer, "src/b.rs");
    let b_rows = rows_of_file(&indexer, b_id);
    std::fs::remove_file(repo.path().join("src/b.rs")).expect("delete b");
    let repo_path = repo.path().to_path_buf();
    let db_path = db.path().to_path_buf();
    let _hook = after_discovery_hook(move || {
        // Discovery has missed src/b.rs; now it comes back with new content and
        // `watch` re-indexes it before this run looks at the database.
        write(&repo_path, "src/b.rs", &body("b_watch"));
        other_writer(
            &db_path,
            "UPDATE project_files SET content_hash = 'zz_watch_0628', last_indexed_at = 'zz_watch_0628' WHERE file_path = 'src/b.rs';",
        );
    });
    incremental_index(&mut indexer).expect("d10: incremental");
    assert_ne!(
        status_of(&indexer, "src/b.rs"),
        "DELETED",
        "d10: a row that watch indexed after discovery must not be tombstoned"
    );
    assert!(
        rows_of_file(&indexer, b_id) == b_rows,
        "d10: its symbols and dependents must be kept"
    );
}

// ---- 0657: legacy spellings of stored paths --------------------------------------

const CANONICAL_B: &str = "src/b.rs";
const LEGACY_B: &str = r"src\b.rs";

fn rename_stored_path(indexer: &ProjectIndexer, old: &str, raw: &str) -> i64 {
    let id = file_id(indexer, old);
    let updated = indexer
        .storage
        .get_connection()
        .execute(
            "UPDATE project_files SET file_path = ?1 WHERE file_path = ?2",
            [raw, old],
        )
        .expect("rename stored path");
    assert_eq!(updated, 1);
    assert_eq!(file_id(indexer, raw), id);
    id
}

fn seed_alias(indexer: &ProjectIndexer, original: &str, raw: &str) -> i64 {
    let conn = indexer.storage.get_connection();
    let inserted = conn
        .execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at) \
             SELECT ?1, language, content_hash, file_size, last_indexed_at \
             FROM project_files WHERE file_path = ?2",
            [raw, original],
        )
        .expect("insert stored alias");
    assert_eq!(inserted, 1);
    let id = file_id(indexer, raw);
    assert_ne!(id, file_id(indexer, original));
    conn.execute(
        "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
         VALUES (?1, 'legacy_alias_symbol', 'legacy_alias_symbol', 'function', 'now')",
        [id],
    )
    .expect("insert alias symbol");
    seed_dependents(indexer, raw);
    id
}

fn assert_incremental_preserves_rows(indexer: &mut ProjectIndexer, raw_paths: &[&str]) {
    let before = dump_tables(indexer);
    for raw in raw_paths {
        assert_eq!(status_of(indexer, raw), "OK");
        assert_eq!(dependent_rows(indexer, raw), 4);
    }
    let stats = incremental_index(indexer).expect("incremental");
    assert_eq!(stats.files_indexed, 0, "incremental run must not reparse");
    assert_eq!(dump_tables(indexer), before);
}

fn set_distinct_hash(indexer: &ProjectIndexer, raw: &str) {
    let updated = indexer
        .storage
        .get_connection()
        .execute(
            "UPDATE project_files SET content_hash = 'different_fixture_hash' WHERE file_path = ?1",
            [raw],
        )
        .expect("change stored hash");
    assert_eq!(updated, 1);
}

#[test]
fn legacy_backslash_only_absent_tombstones_raw_row() {
    let (repo, _db, mut indexer) = fixture(&[CANONICAL_B]);
    let id = rename_stored_path(&indexer, CANONICAL_B, LEGACY_B);
    assert_eq!(dependent_rows(&indexer, LEGACY_B), 4);
    std::fs::remove_file(repo.path().join(CANONICAL_B)).expect("delete b");

    incremental_index(&mut indexer).expect("incremental");

    assert_purged(&indexer, LEGACY_B, id, "backslash-only deletion");
    assert_eq!(file_id(&indexer, LEGACY_B), id);
    let canonical: i64 = indexer
        .storage
        .get_connection()
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE file_path = ?1",
            [CANONICAL_B],
            |row| row.get(0),
        )
        .expect("count canonical rows");
    assert_eq!(canonical, 0);
}

#[test]
fn legacy_aliases_absent_tombstone_both_raw_rows() {
    let (repo, _db, mut indexer) = fixture(&[CANONICAL_B]);
    let canonical_id = file_id(&indexer, CANONICAL_B);
    let legacy_id = seed_alias(&indexer, CANONICAL_B, LEGACY_B);
    assert_eq!(dependent_rows(&indexer, CANONICAL_B), 4);
    assert_eq!(dependent_rows(&indexer, LEGACY_B), 4);
    std::fs::remove_file(repo.path().join(CANONICAL_B)).expect("delete b");

    incremental_index(&mut indexer).expect("incremental");

    for (raw, id) in [(CANONICAL_B, canonical_id), (LEGACY_B, legacy_id)] {
        assert_purged(&indexer, raw, id, "absent aliases");
        assert_eq!(file_id(&indexer, raw), id);
    }
}

#[test]
fn legacy_present_path_preserves_active_rows() {
    let (_repo, _db, mut indexer) = fixture(&[CANONICAL_B]);
    rename_stored_path(&indexer, CANONICAL_B, LEGACY_B);
    assert_incremental_preserves_rows(&mut indexer, &[LEGACY_B]);

    seed_alias(&indexer, LEGACY_B, CANONICAL_B);
    set_distinct_hash(&indexer, LEGACY_B);
    assert_incremental_preserves_rows(&mut indexer, &[CANONICAL_B, LEGACY_B]);

    let canonical = "src/nested/d.rs";
    let first = r"src/nested\d.rs";
    let second = r"src\nested/d.rs";
    for (original, added) in [(first, second), (second, first)] {
        let (repo, _db, mut indexer) = fixture(&[]);
        write(repo.path(), canonical, &body("d"));
        incremental_index(&mut indexer).expect("index nested source");
        rename_stored_path(&indexer, canonical, original);
        seed_dependents(&indexer, original);
        seed_alias(&indexer, original, added);
        set_distinct_hash(&indexer, second);
        assert_incremental_preserves_rows(&mut indexer, &[first, second]);
    }
}

#[test]
fn legacy_unsupported_enrichment_survives_incremental_deletion() {
    let (repo, _db, mut indexer) = fixture(&[CANONICAL_B]);
    let raw = r"src\b.md";
    rename_stored_path(&indexer, CANONICAL_B, raw);
    std::fs::remove_file(repo.path().join(CANONICAL_B)).expect("delete b");

    assert_incremental_preserves_rows(&mut indexer, &[raw]);
}

#[test]
fn legacy_candidate_changed_after_discovery_is_skipped() {
    let (repo, db, mut indexer) = fixture(&[CANONICAL_B]);
    let canonical_id = file_id(&indexer, CANONICAL_B);
    let legacy_id = seed_alias(&indexer, CANONICAL_B, LEGACY_B);
    let legacy_rows = rows_of_file(&indexer, legacy_id);
    std::fs::remove_file(repo.path().join(CANONICAL_B)).expect("delete b");
    let db_path = db.path().to_path_buf();
    let updated_at = "changed_after_discovery_0657";
    let _hook = after_discovery_hook(move || {
        other_writer(
            &db_path,
            &format!(
                "UPDATE project_files SET last_indexed_at = '{updated_at}' WHERE file_path = '{LEGACY_B}';"
            ),
        );
    });

    incremental_index(&mut indexer).expect("incremental");

    assert_purged(&indexer, CANONICAL_B, canonical_id, "changed alias");
    assert_eq!(file_id(&indexer, LEGACY_B), legacy_id);
    assert_eq!(status_of(&indexer, LEGACY_B), "OK");
    let indexed_at: String = indexer
        .storage
        .get_connection()
        .query_row(
            "SELECT last_indexed_at FROM project_files WHERE file_path = ?1",
            [LEGACY_B],
            |row| row.get(0),
        )
        .expect("legacy row timestamp");
    assert_eq!(indexed_at, updated_at);
    assert_eq!(rows_of_file(&indexer, legacy_id), legacy_rows);
}

#[test]
fn legacy_alias_tombstone_fault_rolls_back_both_rows() {
    let (repo, _db, mut indexer) = fixture(&[CANONICAL_B]);
    seed_alias(&indexer, CANONICAL_B, LEGACY_B);
    let before = dump_tables(&indexer);
    std::fs::remove_file(repo.path().join(CANONICAL_B)).expect("delete b");
    install_fault(
        &indexer,
        &tombstone_fault(&format!(
            " AND NEW.file_path = '{LEGACY_B}' AND EXISTS (SELECT 1 FROM main.project_files \
             WHERE file_path = '{CANONICAL_B}' AND parse_status = 'DELETED')"
        )),
    );

    let result = incremental_index(&mut indexer);

    let text = fault_text("legacy alias rollback", &result);
    assert!(text.contains(FAULT), "expected injected fault, got: {text}");
    assert_eq!(dump_tables(&indexer), before);
}
