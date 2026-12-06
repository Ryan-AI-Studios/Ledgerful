//! 0620: a full index on a database that has CI outcome history (spec §3.7).
//!
//! Every fixture is generated in a `tempfile` directory; nothing here opens a
//! real `.ledgerful`. Foreign keys are asserted explicitly on every connection
//! a test depends on (the bundled SQLite enables them by default; the
//! production `StorageManager::init` also sets them).

use super::*;
use crate::config::model::Config;
use crate::index::bindings::FileBinding;
use camino::Utf8PathBuf;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const WORKFLOW: &str = ".github/workflows/ci.yml";

// ---- shared helpers ----------------------------------------------------------

/// On-disk ledger in its own tempdir (`StorageManager::init`, foreign keys on).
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

fn rows(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .expect("count")
}

/// A second connection on the same database with foreign keys **off**, used
/// only to seed history ids that have no `project_files` row.
fn side_conn_fk_off(db_dir: &Path) -> Connection {
    let conn = Connection::open(db_dir.join("ledger.db")).expect("side connection");
    conn.busy_timeout(Duration::from_secs(5))
        .expect("busy timeout");
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .expect("foreign keys off");
    assert_eq!(
        foreign_keys(&conn),
        0,
        "the side connection seeds with foreign keys off"
    );
    conn
}

fn seed_embedding(conn: &Connection) -> i64 {
    conn.execute(
        "INSERT INTO embeddings (entity_type, entity_id, content_hash, model_name, dimensions, vector) \
         VALUES ('ci_diff', 'd1', 'c', 'm', 1, X'00')",
        [],
    )
    .expect("embedding");
    conn.last_insert_rowid()
}

/// One history row for the file record at `path` (shape of the 0613
/// `repair_publish` fixture).
fn seed_history_for_path(conn: &Connection, embedding: i64, path: &str) {
    let inserted = conn
        .execute(
            "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
             SELECT ?1, id, ?2, 'gha', 'pass', 'abc' FROM project_files WHERE file_path = ?2",
            rusqlite::params![embedding, path],
        )
        .expect("history row");
    assert_eq!(inserted, 1, "history row for {path}");
}

/// One history row for a raw file id (dangling when no row has that id).
fn seed_history_for_id(conn: &Connection, embedding: i64, id: i64) {
    conn.execute(
        "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
         VALUES (?1, ?2, 'dangling', 'gha', 'fail', 'def')",
        rusqlite::params![embedding, id],
    )
    .expect("history row by id");
}

/// The `.github/workflows/ci.yml` record a lib `full_index` never creates
/// (`.yml` is not a supported source extension).
fn insert_workflow_row(conn: &Connection) {
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, parser_version, parse_status, last_indexed_at) \
         VALUES (?1, 'YAML', 'h', 9, '1', 'OK', '2026-01-01T00:00:00Z')",
        [WORKFLOW],
    )
    .expect("workflow row");
}

/// Derived rows a full clear must remove (shape of the 0619 failure test).
fn seed_derived_rows(conn: &Connection) {
    let (symbol, file): (i64, i64) = conn
        .query_row(
            "SELECT id, file_id FROM project_symbols ORDER BY id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("a symbol to hang derived rows on");
    conn.execute(
        "INSERT INTO api_routes (method, path_pattern, handler_symbol_id, handler_file_id, framework, last_indexed_at) \
         VALUES ('GET', '/x', ?1, ?2, 'axum', 'now')",
        [symbol, file],
    )
    .expect("api route");
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_file_id, last_indexed_at) \
         VALUES (?1, ?2, ?2, 'now')",
        [symbol, file],
    )
    .expect("test mapping");
}

type Snapshot = BTreeMap<String, (i64, String)>;

/// Every ordinary and shadow table of `main` (reserved `sqlite_*` excluded).
fn main_tables(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare(
            "SELECT name FROM pragma_table_list WHERE schema = 'main' \
             AND type IN ('table', 'shadow') AND substr(name, 1, 7) != 'sqlite_' ORDER BY name",
        )
        .expect("table list");
    stmt.query_map([], |r| r.get(0))
        .expect("tables")
        .collect::<rusqlite::Result<Vec<String>>>()
        .expect("table names")
}

/// Per-table row count and an order-independent hash of every row of every
/// `main` table (own loop, so the RED compiles on the base tree).
fn table_snapshot(conn: &Connection) -> Snapshot {
    let mut out = BTreeMap::new();
    for table in main_tables(conn) {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM main.\"{table}\""))
            .expect("select");
        let cols = stmt.column_count();
        let mut cursor = stmt.query([]).expect("query");
        let mut hashes: Vec<String> = Vec::new();
        while let Some(row) = cursor.next().expect("row") {
            let mut h = blake3::Hasher::new();
            for i in 0..cols {
                let value = row.get_ref(i).expect("value");
                h.update(format!("{value:?}").as_bytes());
                h.update(&[0xff]);
            }
            hashes.push(h.finalize().to_hex().to_string());
        }
        hashes.sort();
        let mut total = blake3::Hasher::new();
        for row_hash in &hashes {
            total.update(row_hash.as_bytes());
        }
        out.insert(
            table,
            (hashes.len() as i64, total.finalize().to_hex().to_string()),
        );
    }
    out
}

/// Tables whose snapshot differs, with their row counts before and after.
fn changed_tables(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    names
        .into_iter()
        .filter(|t| before.get(*t) != after.get(*t))
        .map(|t| {
            format!(
                "{t}: {} -> {}",
                before.get(t).map_or(-1, |v| v.0),
                after.get(t).map_or(-1, |v| v.0)
            )
        })
        .collect()
}

/// The tables a full index never writes (everything but the cleared tables
/// and `index_metadata`).
fn durable_part(snapshot: &Snapshot) -> Snapshot {
    snapshot
        .iter()
        .filter(|(t, _)| {
            !CLEARED_BY_FULL_INDEX.contains(&t.as_str()) && t.as_str() != "index_metadata"
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn cleared_counts(conn: &Connection) -> Vec<(&'static str, i64)> {
    CLEARED_BY_FULL_INDEX
        .iter()
        .map(|t| (*t, rows(conn, t)))
        .collect()
}

fn id_paths(conn: &Connection) -> BTreeMap<i64, String> {
    let mut stmt = conn
        .prepare("SELECT id, file_path FROM project_files ORDER BY id")
        .expect("ids");
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("rows")
        .collect::<rusqlite::Result<_>>()
        .expect("id map")
}

/// Every column of every `project_files` row, by id (byte-identity checks).
fn file_rows(conn: &Connection) -> BTreeMap<i64, Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT * FROM project_files ORDER BY id")
        .expect("file rows");
    let cols = stmt.column_count();
    let mut cursor = stmt.query([]).expect("query");
    let mut out = BTreeMap::new();
    while let Some(row) = cursor.next().expect("row") {
        let id: i64 = row.get(0).expect("id");
        let values = (0..cols)
            .map(|i| format!("{:?}", row.get_ref(i).expect("value")))
            .collect();
        out.insert(id, values);
    }
    out
}

fn id_of(map: &BTreeMap<i64, String>, path: &str) -> i64 {
    map.iter()
        .find(|(_, p)| p.as_str() == path)
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("no row for {path}: {map:?}"))
}

fn status_of(conn: &Connection, id: i64) -> String {
    conn.query_row(
        "SELECT parse_status FROM project_files WHERE id = ?1",
        [id],
        |r| r.get(0),
    )
    .expect("status")
}

fn normalized(path: &str) -> String {
    path.replace('\\', "/")
}

type HistoryJoin = Vec<(String, String, String, String, String)>;

/// The `verify/ci_predictor.rs` join (file path per history row).
fn history_join(conn: &Connection) -> HistoryJoin {
    let mut stmt = conn
        .prepare(
            "SELECT pf.file_path, h.job_name, h.platform, h.outcome, h.commit_hash \
             FROM ci_outcome_history h JOIN project_files pf ON h.ci_file_id = pf.id ORDER BY h.id",
        )
        .expect("join");
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .expect("join rows")
    .collect::<rusqlite::Result<_>>()
    .expect("join")
}

/// History id → normalized path (`None` = no record with that id).
fn history_map(conn: &Connection) -> BTreeMap<i64, Option<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT h.ci_file_id, pf.file_path FROM ci_outcome_history h \
             LEFT JOIN project_files pf ON pf.id = h.ci_file_id",
        )
        .expect("history map");
    stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?.map(|p| normalized(&p)),
        ))
    })
    .expect("rows")
    .collect::<rusqlite::Result<_>>()
    .expect("history map")
}

// ---- RED 1 -----------------------------------------------------------------

/// RED 1 fixture (D11): `src/keep.rs` and `src/old.rs` indexed, the
/// workflow record hand-inserted (its file is on disk too), one history row
/// for each of the three, derived rows to clear, then `src/old.rs` deleted
/// from disk. No trigger and no `scip_indices` row.
fn history_fixture(repo: &Path, db_dir: &Path) -> ProjectIndexer {
    write(repo, "src/keep.rs", "pub fn keep_fn() {}\n");
    write(repo, "src/old.rs", "pub fn old_fn() {}\n");
    write(repo, WORKFLOW, "name: ci\n");
    let mut indexer = disk_indexer(repo, db_dir);
    full_index(&mut indexer).expect("baseline full index");
    {
        let conn = indexer.storage().get_connection();
        assert_eq!(foreign_keys(conn), 1, "the fixture enforces foreign keys");
        insert_workflow_row(conn);
        seed_derived_rows(conn);
        let embedding = seed_embedding(conn);
        for path in ["src/keep.rs", "src/old.rs", WORKFLOW] {
            seed_history_for_path(conn, embedding, path);
        }
        assert_eq!(rows(conn, "ci_outcome_history"), 3, "seeded history count");
    }
    std::fs::remove_file(repo.join("src/old.rs")).expect("delete src/old.rs");
    indexer
}

/// RED 1 (DoD-1a, DoD-3): history blocks the `project_files` delete on the
/// base tree after the 13 earlier deletes committed. After the fix the run
/// succeeds and every history link still resolves to the same file.
#[test]
fn full_index__ci_history_present__succeeds_and_keeps_links() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    let mut indexer = history_fixture(repo.path(), db.path());
    let (before_ids, before_rows, before_join, before_snapshot, pre_counts) = {
        let conn = indexer.storage().get_connection();
        assert_eq!(
            foreign_keys(conn),
            1,
            "foreign keys enforced before the run"
        );
        (
            id_paths(conn),
            file_rows(conn),
            history_join(conn),
            table_snapshot(conn),
            cleared_counts(conn),
        )
    };
    assert_eq!(before_join.len(), 3, "the history join sees all three rows");

    let result = full_index(&mut indexer);

    let conn = indexer.storage().get_connection();
    let post_counts = cleared_counts(conn);
    if let Err(err) = &result {
        panic!(
            "full_index must succeed with CI history present: {err}\n\
             pre-run counts: {pre_counts:?}\npost-failure counts: {post_counts:?}"
        );
    }
    assert_eq!(foreign_keys(conn), 1);
    assert_eq!(
        history_join(conn),
        before_join,
        "the history join returns the same rows"
    );
    let after_snapshot = table_snapshot(conn);
    assert!(
        durable_part(&after_snapshot) == durable_part(&before_snapshot),
        "durable tables unchanged: {:?}",
        changed_tables(&before_snapshot, &after_snapshot)
    );

    let after_ids = id_paths(conn);
    let keep = id_of(&before_ids, "src/keep.rs");
    let old = id_of(&before_ids, "src/old.rs");
    let workflow = id_of(&before_ids, WORKFLOW);
    // (i) present source file: refreshed under the same id.
    assert_eq!(
        after_ids.get(&keep).map(String::as_str),
        Some("src/keep.rs")
    );
    assert_eq!(status_of(conn, keep), "OK");
    let keep_fn_file: i64 = conn
        .query_row(
            "SELECT file_id FROM project_symbols WHERE symbol_name = 'keep_fn'",
            [],
            |r| r.get(0),
        )
        .expect("keep_fn re-indexed");
    assert_eq!(keep_fn_file, keep, "keep_fn belongs to the kept id");
    // (ii) deleted source file: tombstoned under the same id.
    assert_eq!(after_ids.get(&old).map(String::as_str), Some("src/old.rs"));
    assert_eq!(status_of(conn, old), "DELETED");
    // (iii) workflow record whose file is present: byte-identical.
    assert_eq!(
        file_rows(conn).get(&workflow),
        before_rows.get(&workflow),
        "the workflow record is byte-identical"
    );
    // No pre-existing id now names a different file.
    for (id, path) in &before_ids {
        if let Some(now) = after_ids.get(id) {
            assert_eq!(normalized(now), normalized(path), "id {id} was re-pointed");
        }
    }
}

// ---- RED 2 -----------------------------------------------------------------

/// RED 2 fixture (D11): same tree, **no** history, existing symbols and
/// derived rows, one `scip_indices` row and a trigger that aborts its delete
/// (a row trigger fires only on an existing row).
fn trigger_fixture(repo: &Path, db_dir: &Path) -> ProjectIndexer {
    write(repo, "src/keep.rs", "pub fn keep_fn() {}\n");
    write(repo, "src/old.rs", "pub fn old_fn() {}\n");
    write(repo, WORKFLOW, "name: ci\n");
    let mut indexer = disk_indexer(repo, db_dir);
    full_index(&mut indexer).expect("baseline full index");
    {
        let conn = indexer.storage().get_connection();
        assert_eq!(foreign_keys(conn), 1, "the fixture enforces foreign keys");
        seed_derived_rows(conn);
        conn.execute_batch(
            "INSERT INTO scip_indices (index_path, blake3_hash, indexed_at) \
               VALUES ('/tmp/x.scip', 'abc', datetime('now'));
             CREATE TRIGGER block_scip_delete BEFORE DELETE ON scip_indices \
               BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .expect("scip row and trigger");
        assert_eq!(rows(conn, "scip_indices"), 1);
        assert!(rows(conn, "project_symbols") > 0, "symbols exist");
        assert_eq!(rows(conn, "ci_outcome_history"), 0, "no blocking history");
    }
    indexer
}

/// RED 2 (DoD-1b, DoD-5): on the base tree the trigger fires at the 15th
/// delete after 14 committed (symbols and files already gone). After the fix
/// the pre-flight refuses, naming the trigger, before any write.
#[test]
fn full_index__trigger_on_written_table__refused_before_any_write() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    let mut indexer = trigger_fixture(repo.path(), db.path());
    let before = {
        let conn = indexer.storage().get_connection();
        assert_eq!(foreign_keys(conn), 1);
        table_snapshot(conn)
    };

    let result = full_index(&mut indexer);

    let err = match result {
        Ok(_) => panic!("a trigger on a cleared table must refuse the run"),
        Err(e) => e.to_string(),
    };
    let after = table_snapshot(indexer.storage().get_connection());
    assert!(
        after == before,
        "nothing may change (error: {err}); changed: {:?}",
        changed_tables(&before, &after)
    );
    assert!(
        err.contains("Full index refused") && err.contains("block_scip_delete"),
        "{err}"
    );
}

// ---- Dangling history ids (D4, D7, D16) ----------------------------------

#[derive(Clone, Copy, Debug)]
enum DanglingCase {
    /// History references a live row and an id above every row.
    AboveEveryRow,
    /// History references the highest live row and an id below it.
    BelowHighestRow,
}

struct DanglingFixture {
    indexer: ProjectIndexer,
    /// Highest id history references (dangling included) or retained.
    high_water: i64,
    /// History ids that have no record.
    dangling: Vec<i64>,
    /// Live history-referenced ids (retained by the run).
    retained: BTreeSet<i64>,
}

fn write_sources(repo: &Path, names: &[&str]) {
    for name in names {
        write(
            repo,
            &format!("src/{name}.rs"),
            &format!("pub fn {name}_fn() {{}}\n"),
        );
    }
}

fn dangling_fixture(repo: &Path, db_dir: &Path, case: DanglingCase) -> DanglingFixture {
    write_sources(repo, &["a", "b", "c", "d", "e"]);
    let mut indexer = disk_indexer(repo, db_dir);
    full_index(&mut indexer).expect("baseline full index");
    let ids = id_paths(indexer.storage().get_connection());
    assert_eq!(ids.keys().copied().collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
    let side = side_conn_fk_off(db_dir);
    let embedding = seed_embedding(&side);
    let fixture = match case {
        DanglingCase::AboveEveryRow => {
            seed_history_for_id(&side, embedding, 1);
            seed_history_for_id(&side, embedding, 10);
            (10, vec![10], BTreeSet::from([1]))
        }
        DanglingCase::BelowHighestRow => {
            side.execute_batch(
                "DELETE FROM project_symbols WHERE file_id = 2;
                 DELETE FROM file_bindings WHERE file_id = 2;
                 DELETE FROM project_files WHERE id = 2;",
            )
            .expect("drop record 2");
            seed_history_for_id(&side, embedding, 2);
            seed_history_for_id(&side, embedding, 5);
            (5, vec![2], BTreeSet::from([5]))
        }
    };
    drop(side);
    write_sources(repo, &["f", "g"]);
    assert_eq!(foreign_keys(indexer.storage().get_connection()), 1);
    DanglingFixture {
        indexer,
        high_water: fixture.0,
        dangling: fixture.1,
        retained: fixture.2,
    }
}

/// Shared post-run checks: history untouched, every dangling id still has
/// no record, and every record that is not a retained one sits above `H`.
fn assert_never_reissued(
    conn: &Connection,
    fixture_high_water: i64,
    dangling: &[i64],
    retained: &BTreeSet<i64>,
    history_before: &(i64, String),
    map_before: &BTreeMap<i64, Option<String>>,
) {
    let after = table_snapshot(conn);
    assert_eq!(
        after.get("ci_outcome_history"),
        Some(history_before),
        "history rows unchanged"
    );
    assert_eq!(
        &history_map(conn),
        map_before,
        "history id -> path unchanged"
    );
    let ids = id_paths(conn);
    for id in dangling {
        assert!(
            !ids.contains_key(id),
            "dangling id {id} was reissued: {ids:?}"
        );
    }
    let new_ids: Vec<i64> = ids
        .keys()
        .copied()
        .filter(|id| !retained.contains(id))
        .collect();
    assert!(!new_ids.is_empty(), "the run inserted new records");
    assert!(
        new_ids.iter().all(|id| *id > fixture_high_water),
        "every new id must be above H = {fixture_high_water}: {ids:?}"
    );
}

/// Cases A and B (D16): these also hold live history-referenced rows, so on
/// the base tree they fail at the foreign-key delete like RED 1.
#[rstest::rstest]
#[case::a_above_every_row(DanglingCase::AboveEveryRow)]
#[case::b_below_highest_row(DanglingCase::BelowHighestRow)]
fn full_index__dangling_history_id__with_live_referenced_rows__never_reissued(
    #[case] case: DanglingCase,
) {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    let mut fx = dangling_fixture(repo.path(), db.path(), case);
    let (history_before, map_before) = {
        let conn = fx.indexer.storage().get_connection();
        let snap = table_snapshot(conn);
        (
            snap.get("ci_outcome_history")
                .cloned()
                .expect("history table"),
            history_map(conn),
        )
    };
    if let Err(err) = full_index(&mut fx.indexer) {
        panic!("{case:?}: full_index must succeed: {err}");
    }
    assert_never_reissued(
        fx.indexer.storage().get_connection(),
        fx.high_water,
        &fx.dangling,
        &fx.retained,
        &history_before,
        &map_before,
    );
}

/// Case C (D4/D7 RED): **all** history ids dangle and no record survives the
/// clear. On the base tree the run succeeds and the first new file takes
/// id 1.
#[test]
fn full_index__dangling_history_id__all_dangling__never_reissued() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b", "c"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    {
        let side = side_conn_fk_off(db.path());
        let embedding = seed_embedding(&side);
        seed_history_for_id(&side, embedding, 7);
    }
    let (history_before, map_before) = {
        let conn = indexer.storage().get_connection();
        assert_eq!(foreign_keys(conn), 1);
        assert_eq!(rows(conn, "project_files"), 3);
        let snap = table_snapshot(conn);
        (
            snap.get("ci_outcome_history")
                .cloned()
                .expect("history table"),
            history_map(conn),
        )
    };
    assert_eq!(map_before, BTreeMap::from([(7, None)]));
    if let Err(err) = full_index(&mut indexer) {
        panic!("full_index must succeed: {err}");
    }
    assert_never_reissued(
        indexer.storage().get_connection(),
        7,
        &[7],
        &BTreeSet::new(),
        &history_before,
        &map_before,
    );
}

// ---- LCOV file row (D16, D20) ----------------------------------------------

/// The `lcov.info` record is created on a migrated database, above a
/// dangling history id. On the base tree the insert omits the `NOT NULL`
/// `last_indexed_at` and its caller swallows the error, so the row is
/// asserted, not the `Result`. Coverage mappings are only observed.
#[test]
fn test_mapping__lcov_file_row__is_inserted_on_a_migrated_db() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    write(
        repo.path(),
        "lcov.info",
        "SF:src/a.rs\nDA:1,1\nend_of_record\nSF:src/b.rs\nDA:1,0\nend_of_record\n",
    );
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("index the covered sources");
    {
        let side = side_conn_fk_off(db.path());
        let embedding = seed_embedding(&side);
        seed_history_for_id(&side, embedding, 9);
    }
    assert_eq!(foreign_keys(indexer.storage().get_connection()), 1);

    let _ = indexer
        .extract_test_mappings()
        .expect("test mapping extract");

    let conn = indexer.storage().get_connection();
    type LcovRow = (i64, Option<String>, Option<String>, String);
    let lcov: Vec<LcovRow> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, last_indexed_at, language, parse_status FROM project_files \
                 WHERE file_path = 'lcov.info'",
            )
            .expect("lcov rows");
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("lcov rows")
    };
    let coverage: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM test_mapping WHERE mapping_kind = 'COVERAGE'",
            [],
            |r| r.get(0),
        )
        .expect("coverage count");
    eprintln!("0620 observation: COVERAGE test_mapping rows after the LCOV import = {coverage}");
    assert_eq!(lcov.len(), 1, "exactly one lcov.info record: {lcov:?}");
    let (id, last_indexed_at, language, status) = &lcov[0];
    assert!(last_indexed_at.is_some(), "last_indexed_at is set");
    assert_eq!(language.as_deref(), Some("LCOV"));
    assert_eq!(status, "OK");
    assert!(
        *id > 9,
        "the lcov.info id {id} is above the dangling history id 9"
    );
}

// ---- Contention: the clear waits for a writer (D8) ------------------------

/// A second connection holds `BEGIN IMMEDIATE`; it commits only after the
/// clear's busy handler has fired (an observed wait, no sleeps to release).
/// Expected green on the base tree too (each autocommit delete waits).
#[test]
fn clear_project_data__waits_for_a_competing_writer() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let mut storage = indexer.into_storage();

    let blocker = Connection::open(db.path().join("ledger.db")).expect("blocker");
    blocker
        .busy_timeout(Duration::from_secs(5))
        .expect("busy timeout");
    blocker
        .execute_batch(
            "BEGIN IMMEDIATE; \
             INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('competing_writer', '1');",
        )
        .expect("hold the write lock");

    let (blocked_tx, blocked_rx) = std::sync::mpsc::channel::<()>();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in = calls.clone();
    let attempt = Instant::now();
    storage
        .get_connection_mut()
        .busy_handler(Some(move |_count: i32| {
            if calls_in.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = blocked_tx.send(());
            }
            if attempt.elapsed() > Duration::from_secs(5) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
            true
        }))
        .expect("busy handler");
    let committer = std::thread::spawn(move || {
        let seen = blocked_rx.recv_timeout(Duration::from_secs(10)).is_ok();
        blocker
            .execute_batch("COMMIT;")
            .expect("commit the blocker");
        seen
    });

    let result = clear_project_data(&mut storage).map_err(|e| e.to_string());
    let seen = committer.join().expect("committer thread");
    assert!(
        seen,
        "the clear must have been blocked by the competing writer"
    );
    assert!(calls.load(Ordering::SeqCst) >= 1, "busy handler ran");
    assert!(result.is_ok(), "the clear waits, then succeeds: {result:?}");
    let conn = storage.get_connection();
    assert_eq!(rows(conn, "project_files"), 0);
    assert_eq!(rows(conn, "project_symbols"), 0);
    let competing: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM index_metadata WHERE key = 'competing_writer'",
            [],
            |r| r.get(0),
        )
        .expect("competing row");
    assert_eq!(competing, 1, "the competing writer committed first");
}

// ---- Lock-window fixture (D14) ---------------------------------------------

const LOCK_HISTORY_ROWS: i64 = 20_000;
const LOCK_HISTORY_FILES: i64 = 200;
const LOCK_BATCH_FILES: usize = 500;
const LOCK_SYMBOLS_PER_FILE: usize = 20;
const LOCK_BINDINGS_PER_FILE: usize = 3;

/// Disk ledger with `LOCK_HISTORY_ROWS` history rows spread over
/// `LOCK_HISTORY_FILES` file ids, so `MAX(ci_file_id)` really scans.
fn lock_window_fixture(db_dir: &Path) -> StorageManager {
    let storage = StorageManager::init(&db_dir.join("ledger.db")).expect("storage");
    {
        let conn = storage.get_connection();
        assert_eq!(foreign_keys(conn), 1);
        let tx = conn.unchecked_transaction().expect("seed tx");
        for i in 0..LOCK_HISTORY_FILES {
            tx.execute(
                "INSERT INTO project_files (file_path, language, parser_version, parse_status, last_indexed_at) \
                 VALUES (?1, 'Rust', '1', 'OK', 'now')",
                [format!("hist/f{i:03}.rs")],
            )
            .expect("history file");
        }
        let embedding = seed_embedding(&tx);
        let mut stmt = tx
            .prepare(
                "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
                 VALUES (?1, ?2, 'job', 'gha', 'pass', 'abc')",
            )
            .expect("history insert");
        for i in 0..LOCK_HISTORY_ROWS {
            stmt.execute([embedding, (i % LOCK_HISTORY_FILES) + 1])
                .expect("history row");
        }
        drop(stmt);
        tx.commit().expect("seed commit");
    }
    storage
}

fn lock_symbol(qualified: String, name: String, line: i32) -> ProjectSymbol {
    ProjectSymbol {
        id: None,
        file_id: 0,
        qualified_name: qualified,
        symbol_name: name,
        symbol_kind: "Function".to_string(),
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

fn lock_file(path: String) -> ProjectFile {
    ProjectFile {
        id: None,
        file_path: path,
        language: Some("Rust".to_string()),
        content_hash: Some("h".to_string()),
        git_blob_oid: None,
        file_size: Some(10),
        mtime_ns: None,
        parser_version: "1".to_string(),
        parse_status: "OK".to_string(),
        last_indexed_at: "now".to_string(),
    }
}

type Batch = (
    Vec<ProjectFile>,
    Vec<Vec<ProjectSymbol>>,
    Vec<Vec<FileBinding>>,
);

/// One full batch: `LOCK_BATCH_FILES` new files, each with
/// `LOCK_SYMBOLS_PER_FILE` symbols and `LOCK_BINDINGS_PER_FILE` bindings.
fn lock_window_batch(prefix: &str) -> Batch {
    let paths: Vec<String> = (0..LOCK_BATCH_FILES)
        .map(|i| format!("{prefix}/b{i:03}.rs"))
        .collect();
    let files = paths.iter().map(|p| lock_file(p.clone())).collect();
    let symbols = paths
        .iter()
        .map(|p| {
            (0..LOCK_SYMBOLS_PER_FILE)
                .map(|k| lock_symbol(format!("{p}::s{k}"), format!("s{k}"), k as i32 + 1))
                .collect()
        })
        .collect();
    let bindings = paths
        .iter()
        .map(|_| {
            (0..LOCK_BINDINGS_PER_FILE)
                .map(|k| FileBinding {
                    bound_name: format!("dep{k}"),
                    source_path: format!("crate::dep{k}"),
                    binding_kind: "use".to_string(),
                    is_enumerable: true,
                    is_local: true,
                })
                .collect()
        })
        .collect();
    (files, symbols, bindings)
}

/// D14 base measurement (`T_free` of the full batch writer at the stated
/// volume, no contender). A measurement, not an assertion:
/// `cargo nextest run --lib --run-ignored only -E 'test(/insert_batch__lock_window_fixture__records_t_free/)' --no-capture`.
#[test]
#[ignore = "measurement (0620 D14 T_free); run with --run-ignored only"]
fn insert_batch__lock_window_fixture__records_t_free() {
    let db = tempfile::tempdir().expect("db");
    let mut storage = lock_window_fixture(db.path());
    let (files, symbols, bindings) = lock_window_batch("src");
    let start = Instant::now();
    insert_batch(&mut storage, &files, &symbols, &bindings).expect("batch");
    let t_free = start.elapsed();
    let conn = storage.get_connection();
    eprintln!(
        "0620 T_free insert_batch: {t_free:?} (history {} rows, files {}, symbols {}, bindings {})",
        rows(conn, "ci_outcome_history"),
        rows(conn, "project_files"),
        rows(conn, "project_symbols"),
        rows(conn, "file_bindings"),
    );
}
