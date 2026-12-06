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
use rusqlite::{Connection, OptionalExtension};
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

// ---- Phase 2/3 helpers -------------------------------------------------------

/// A second connection on the ledger (reads and raw seeding; foreign keys on).
fn open_db(db_dir: &Path) -> Connection {
    let conn = Connection::open(db_dir.join("ledger.db")).expect("connection");
    conn.busy_timeout(Duration::from_secs(5))
        .expect("busy timeout");
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .expect("foreign keys on");
    conn
}

/// A second indexer on the same ledger without a Cozo store (a second Cozo
/// open of the same directory is not allowed), as a concurrent process.
fn second_indexer(repo: &Path, db_dir: &Path) -> ProjectIndexer {
    let root = Utf8PathBuf::from_path_buf(repo.to_path_buf()).expect("utf8 repo");
    let storage = StorageManager::init_staging(&db_dir.join("ledger.db"), root.clone())
        .expect("second storage");
    ProjectIndexer::new(storage, root, Config::default())
}

/// Id of the record whose `/`-normalized path is `path`, if any.
fn id_at(conn: &Connection, path: &str) -> Option<i64> {
    conn.query_row(
        "SELECT id FROM project_files WHERE replace(file_path, '\\', '/') = ?1",
        [path],
        |r| r.get(0),
    )
    .optional()
    .expect("id lookup")
}

fn snapshot_of(indexer: &ProjectIndexer) -> Snapshot {
    table_snapshot(indexer.storage().get_connection())
}

/// Drop record `id` (and its symbols and bindings) with foreign keys off and
/// leave one history row pointing at it: a dangling history id.
fn make_dangling(db_dir: &Path, id: i64) {
    let side = side_conn_fk_off(db_dir);
    let embedding = seed_embedding(&side);
    side.execute("DELETE FROM project_symbols WHERE file_id = ?1", [id])
        .expect("symbols");
    side.execute("DELETE FROM file_bindings WHERE file_id = ?1", [id])
        .expect("bindings");
    side.execute("DELETE FROM project_files WHERE id = ?1", [id])
        .expect("record");
    seed_history_for_id(&side, embedding, id);
}

/// The fixture embedding id, created on first use (`embeddings` is unique on
/// `(entity_type, entity_id, model_name)`, so a second seed would fail).
fn embedding_id(conn: &Connection) -> i64 {
    conn.execute(
        "INSERT OR IGNORE INTO embeddings (entity_type, entity_id, content_hash, model_name, dimensions, vector) \
         VALUES ('ci_diff', 'd1', 'c', 'm', 1, X'00')",
        [],
    )
    .expect("embedding");
    conn.query_row(
        "SELECT id FROM embeddings WHERE entity_type = 'ci_diff' AND entity_id = 'd1' AND model_name = 'm'",
        [],
        |r| r.get(0),
    )
    .expect("embedding id")
}

// ---- 2b: the allocator ------------------------------------------------------

/// DoD-10 (§3.5 clause 5): at a floor of `i64::MAX` a new record fails cleanly
/// and nothing is written; a batch that only updates existing records is not
/// blocked.
#[test]
fn file_id_allocator__floor_at_i64_max__errors_cleanly() {
    let db = tempfile::tempdir().expect("db");
    let mut storage = StorageManager::init(&db.path().join("ledger.db")).expect("storage");
    storage
        .get_connection()
        .execute(
            "INSERT INTO project_files (id, file_path, language, parser_version, parse_status, last_indexed_at) \
             VALUES (?1, 'src/max.rs', 'Rust', '1', 'OK', 'now')",
            [i64::MAX],
        )
        .expect("record at i64::MAX");
    {
        let tx = storage
            .get_connection()
            .unchecked_transaction()
            .expect("tx");
        let mut alloc = crate::index::rows::FileIdAllocator::begin(&tx).expect("begin");
        let err = alloc.allocate().expect_err("no id is left").to_string();
        assert!(err.contains("exhausted"), "{err}");
    }
    let before = table_snapshot(storage.get_connection());
    let err = insert_batch(
        &mut storage,
        &[lock_file("src/new.rs".to_string())],
        &[vec![]],
        &[vec![]],
    )
    .expect_err("a new record cannot be allocated")
    .to_string();
    assert!(err.contains("exhausted"), "{err}");
    let err = upsert_batch(
        &mut storage,
        &[lock_file("src/new.rs".to_string())],
        &[vec![]],
        &[vec![]],
    )
    .expect_err("a new record cannot be allocated")
    .to_string();
    assert!(err.contains("exhausted"), "{err}");
    assert!(
        table_snapshot(storage.get_connection()) == before,
        "nothing was written"
    );
    upsert_batch(
        &mut storage,
        &[lock_file("src/max.rs".to_string())],
        &[vec![]],
        &[vec![]],
    )
    .expect("an update-only batch needs no new id");
    assert_eq!(
        id_at(storage.get_connection(), "src/max.rs"),
        Some(i64::MAX)
    );
}

/// UNVERIFIED-8: a hand-made schema without `ci_outcome_history` uses the
/// `project_files` floor alone; outside a transaction the allocator refuses.
#[test]
fn file_id_allocator__missing_history_table__uses_project_files_only() {
    let conn = Connection::open_in_memory().expect("memory db");
    conn.execute_batch(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT NOT NULL UNIQUE);
         INSERT INTO project_files (id, file_path) VALUES (4, 'a.rs');",
    )
    .expect("hand-made schema");
    let err = crate::index::rows::FileIdAllocator::begin(&conn)
        .expect_err("autocommit is refused")
        .to_string();
    assert!(err.contains("write transaction"), "{err}");
    let tx = conn.unchecked_transaction().expect("tx");
    let mut alloc = crate::index::rows::FileIdAllocator::begin(&tx).expect("begin");
    assert_eq!(alloc.allocate().expect("first"), 5);
    assert_eq!(alloc.allocate().expect("second"), 6);
}

/// The seven production writers of `project_files` (spec §3.2a).
#[derive(Clone, Copy, Debug)]
enum WriterCase {
    FullBatch,
    UpsertBatchRows,
    WatchApply,
    CiGates,
    Docs,
    EnvSchema,
    Lcov,
}

/// DoD-10 (D7, D16): every writer takes its new id above the highest id CI
/// history references. The dangling id is the old highest record, exactly the
/// id SQLite's implicit `max(rowid) + 1` would hand out next, so reverting any
/// one writer to the implicit id fails its own case.
#[rstest::rstest]
#[case::full_batch(WriterCase::FullBatch)]
#[case::upsert_batch_rows(WriterCase::UpsertBatchRows)]
#[case::watch_apply(WriterCase::WatchApply)]
#[case::ci_gates(WriterCase::CiGates)]
#[case::docs(WriterCase::Docs)]
#[case::env_schema(WriterCase::EnvSchema)]
#[case::lcov(WriterCase::Lcov)]
fn project_files__writers__never_take_a_history_referenced_id(#[case] writer: WriterCase) {
    writer_never_reissues(writer, false);
}

/// 0620 review P1: the same with the history table spelled
/// `CI_OUTCOME_HISTORY` (SQLite identifiers are case-insensitive; 0613's
/// repair suite covers this spelling).
#[rstest::rstest]
#[case::full_batch(WriterCase::FullBatch)]
#[case::upsert_batch_rows(WriterCase::UpsertBatchRows)]
#[case::watch_apply(WriterCase::WatchApply)]
#[case::ci_gates(WriterCase::CiGates)]
#[case::docs(WriterCase::Docs)]
#[case::env_schema(WriterCase::EnvSchema)]
#[case::lcov(WriterCase::Lcov)]
fn project_files__uppercase_history_table__writers_never_take_a_history_referenced_id(
    #[case] writer: WriterCase,
) {
    writer_never_reissues(writer, true);
}

/// Rename the history table to `CI_OUTCOME_HISTORY` (as the 0613 repair
/// suite does), on a side connection with foreign keys off.
fn uppercase_history_table(db_dir: &Path) {
    side_conn_fk_off(db_dir)
        .execute_batch(
            "ALTER TABLE ci_outcome_history RENAME TO ci_outcome_history_tmp;
             ALTER TABLE ci_outcome_history_tmp RENAME TO CI_OUTCOME_HISTORY;",
        )
        .expect("case-variant history table");
}

fn writer_never_reissues(writer: WriterCase, uppercase: bool) {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let dangling = id_at(indexer.storage().get_connection(), "src/b.rs").expect("b");
    assert_eq!(dangling, 2, "{writer:?}: b is the highest record");
    make_dangling(db.path(), dangling);
    if uppercase {
        uppercase_history_table(db.path());
    }
    let map_before = history_map(indexer.storage().get_connection());
    assert_eq!(map_before, BTreeMap::from([(dangling, None)]));

    let path = match writer {
        WriterCase::FullBatch => {
            insert_batch(
                indexer.storage_mut(),
                &[lock_file("src/new.rs".to_string())],
                &[vec![]],
                &[vec![]],
            )
            .expect("full batch");
            "src/new.rs"
        }
        WriterCase::UpsertBatchRows => {
            upsert_batch(
                indexer.storage_mut(),
                &[lock_file("src/new.rs".to_string())],
                &[vec![]],
                &[vec![]],
            )
            .expect("incremental batch");
            "src/new.rs"
        }
        WriterCase::WatchApply => {
            write(repo.path(), "src/new.rs", "pub fn new_fn() {}\n");
            let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8");
            let mut engine =
                crate::index::incremental::IncrementalSyncEngine::new(indexer, root.clone());
            engine
                .process_batch(&crate::watch::batch::WatchBatch::new(vec![
                    crate::watch::batch::WatchEvent {
                        path: root.join("src/new.rs"),
                        kind: crate::watch::batch::WatchEventKind::Create,
                    },
                ]))
                .expect("watch apply");
            let conn = open_db(db.path());
            assert_written_above(&conn, writer, "src/new.rs", dangling, &map_before);
            return;
        }
        WriterCase::CiGates => {
            write(
                repo.path(),
                WORKFLOW,
                "name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n",
            );
            indexer.extract_ci_gates().expect("ci gates");
            WORKFLOW
        }
        WriterCase::Docs => {
            write(repo.path(), "README.md", "# Title\n\nSome text.\n");
            indexer.index_docs().expect("docs");
            "README.md"
        }
        WriterCase::EnvSchema => {
            write(repo.path(), ".env.example", "FIXTURE_KEY=\n");
            indexer.extract_env_schema().expect("env schema");
            ".env.example"
        }
        WriterCase::Lcov => {
            write(
                repo.path(),
                "lcov.info",
                "SF:src/a.rs\nDA:1,1\nend_of_record\n",
            );
            indexer.extract_test_mappings().expect("test mappings");
            "lcov.info"
        }
    };
    assert_written_above(
        indexer.storage().get_connection(),
        writer,
        path,
        dangling,
        &map_before,
    );
}

fn assert_written_above(
    conn: &Connection,
    writer: WriterCase,
    path: &str,
    dangling: i64,
    map_before: &BTreeMap<i64, Option<String>>,
) {
    let id = id_at(conn, path).unwrap_or_else(|| panic!("{writer:?}: no record for {path}"));
    assert!(
        id > dangling,
        "{writer:?}: new record {path} took id {id}, not above the history id {dangling}"
    );
    assert!(
        !id_paths(conn).contains_key(&dangling),
        "{writer:?}: the dangling id {dangling} was reissued"
    );
    assert_eq!(
        &history_map(conn),
        map_before,
        "{writer:?}: history id -> path unchanged"
    );
}

// ---- Phase 3: the clear transaction ------------------------------------------

/// DoD-5: an error after the derived deletes (inside the clear transaction)
/// rolls back every table, and the run-scoped pin set is reset.
#[test]
fn clear_project_data__fault_after_derived_deletes__rolls_back_everything() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    let mut indexer = history_fixture(repo.path(), db.path());
    let before = snapshot_of(&indexer);
    let deletes_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = deletes_seen.clone();
    let hook: ClearFault = Arc::new(move |conn: &rusqlite::Connection| {
        let symbols: i64 = conn
            .query_row("SELECT COUNT(*) FROM project_symbols", [], |r| r.get(0))
            .expect("symbols inside the clear");
        let files: i64 = conn
            .query_row("SELECT COUNT(*) FROM project_files", [], |r| r.get(0))
            .expect("files inside the clear");
        // Every derived row is gone; only the three referenced records stay.
        seen.store(symbols == 0 && files == 3, Ordering::SeqCst);
        Err(miette::miette!("injected clear fault"))
    });

    let err = full_index_with_clear_fault(&mut indexer, IndexRunOpts::default(), hook)
        .expect_err("the fault fails the run")
        .to_string();

    assert!(err.contains("injected clear fault"), "{err}");
    assert!(
        deletes_seen.load(Ordering::SeqCst),
        "the hook ran after the deletes"
    );
    let after = snapshot_of(&indexer);
    assert!(
        after == before,
        "everything rolled back; changed: {:?}",
        changed_tables(&before, &after)
    );
    assert!(
        indexer.pinned_files.before.is_empty() && indexer.pinned_files.by_path.is_empty(),
        "pinned_files is reset on the error path"
    );
}

/// DoD-5 (D10): a foreign key from an unclassified table into a written table
/// refuses the run before any write (independent of the trigger test).
#[test]
fn full_index__unknown_inbound_fk__refused_before_any_write() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    indexer
        .storage()
        .get_connection()
        .execute_batch(
            "CREATE TABLE probe_refs (id INTEGER PRIMARY KEY, file_id INTEGER REFERENCES project_files(id));
             INSERT INTO probe_refs (file_id) VALUES (1);",
        )
        .expect("unknown inbound foreign key");
    let before = snapshot_of(&indexer);

    let err = full_index(&mut indexer)
        .expect_err("an unknown inbound foreign key refuses the run")
        .to_string();

    let after = snapshot_of(&indexer);
    assert!(
        after == before,
        "nothing may change ({err}); changed: {:?}",
        changed_tables(&before, &after)
    );
    assert!(
        err.contains("Full index refused")
            && err.contains("probe_refs")
            && err.contains("Nothing was changed"),
        "{err}"
    );
}

/// DoD-5 (D9): two history-referenced records that share one normalized path
/// refuse the run inside the clear transaction; nothing changes.
#[test]
fn full_index__ambiguous_normalized_keys__refused_before_any_write() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "x"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let (forward, back) = {
        let conn = indexer.storage().get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, parser_version, parse_status, last_indexed_at) \
             VALUES ('src\\x.rs', 'Rust', '1', 'OK', 'legacy')",
            [],
        )
        .expect("legacy twin");
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "src/x.rs");
        seed_history_for_path(conn, embedding, "src\\x.rs");
        let ids = id_paths(conn);
        (id_of(&ids, "src/x.rs"), id_of(&ids, "src\\x.rs"))
    };
    let before = snapshot_of(&indexer);

    let err = full_index(&mut indexer)
        .expect_err("ambiguous retained records refuse the run")
        .to_string();

    let after = snapshot_of(&indexer);
    assert!(
        after == before,
        "nothing may change ({err}); changed: {:?}",
        changed_tables(&before, &after)
    );
    let (low, high) = (forward.min(back), forward.max(back));
    assert!(
        err.contains(&format!(
            "history-referenced file records {low} and {high} share the path `src/x.rs`"
        )) && err.contains("Nothing was changed"),
        "{err}"
    );
}

// ---- Phase 3: adoption and ids -------------------------------------------------

/// DoD-4 (§3.2): the adopted record's symbols and bindings carry the pinned
/// id, which is not the connection's last insert rowid (a new file is
/// inserted before it in the same batch).
#[test]
fn full_index__adopted_row__symbols_and_bindings_use_pinned_id() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    let body = "use std::collections::HashMap;\n\npub fn kept_fn(m: &HashMap<u32, u32>) -> usize { m.len() }\n";
    write(repo.path(), "src/m.rs", body);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let pinned = {
        let conn = indexer.storage().get_connection();
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "src/m.rs");
        id_at(conn, "src/m.rs").expect("m")
    };
    // Sorted before `src/m.rs`, so it is inserted first in the batch.
    write_sources(repo.path(), &["a"]);

    full_index(&mut indexer).expect("full index with history");

    let conn = indexer.storage().get_connection();
    assert_eq!(id_at(conn, "src/m.rs"), Some(pinned), "pinned id kept");
    let fresh = id_at(conn, "src/a.rs").expect("a");
    assert!(fresh > pinned, "the new file is above the pinned id");
    let owners = |table: &str| -> BTreeSet<i64> {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT DISTINCT t.file_id FROM {table} t JOIN project_files pf ON pf.id = t.file_id \
                 WHERE pf.file_path = 'src/m.rs'"
            ))
            .expect("owners");
        stmt.query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("owners")
    };
    let kept_fn: i64 = conn
        .query_row(
            "SELECT file_id FROM project_symbols WHERE symbol_name = 'kept_fn'",
            [],
            |r| r.get(0),
        )
        .expect("kept_fn indexed");
    assert_eq!(kept_fn, pinned, "kept_fn belongs to the pinned id");
    let a_fn: i64 = conn
        .query_row(
            "SELECT file_id FROM project_symbols WHERE symbol_name = 'a_fn'",
            [],
            |r| r.get(0),
        )
        .expect("a_fn indexed");
    assert_eq!(a_fn, fresh, "a_fn belongs to the new file");
    assert_eq!(
        owners("file_bindings"),
        BTreeSet::from([pinned]),
        "bindings use the pinned id"
    );
    let stray: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_bindings WHERE file_id NOT IN (SELECT id FROM project_files)",
            [],
            |r| r.get(0),
        )
        .expect("stray bindings");
    assert_eq!(stray, 0);
}

/// Ids of a full build, keyed by path.
fn ids_by_path(conn: &Connection) -> BTreeMap<String, i64> {
    id_paths(conn).into_iter().map(|(id, p)| (p, id)).collect()
}

fn workers_opts(workers: usize) -> IndexRunOpts {
    IndexRunOpts {
        workers,
        ..IndexRunOpts::default()
    }
}

/// DoD-6 (§3.5 clause 1): without history a full build gives ids `1..N` in
/// sorted path order for any worker count.
#[rstest::rstest]
#[case::one_worker(1)]
#[case::four_workers(4)]
fn full_index__history_free__ids_are_1_to_n_in_walker_order(#[case] workers: usize) {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    let mut paths = Vec::new();
    for d in 0..3 {
        for f in 0..4 {
            let rel = format!("d{d}/f{f}.rs");
            write(repo.path(), &rel, &format!("pub fn f_{d}_{f}() {{}}\n"));
            paths.push(rel);
        }
    }
    paths.sort();
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index_with(&mut indexer, workers_opts(workers)).expect("first build");
    full_index_with(&mut indexer, workers_opts(workers)).expect("rebuild");
    let ids = id_paths(indexer.storage().get_connection());
    let expected: BTreeMap<i64, String> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| (i as i64 + 1, p.clone()))
        .collect();
    assert_eq!(ids, expected, "workers = {workers}");
}

/// DoD-6 (§3.5 clause 2): preserved records keep their ids; every other file
/// takes `H + 1, H + 2, ...` in sorted path order; the same for 1 and 4
/// workers.
#[test]
fn full_index__preserved_ids__new_files_follow_sorted_order_above_preserved() {
    let mut runs = Vec::new();
    for workers in [1usize, 4] {
        let repo = tempfile::tempdir().expect("repo");
        let db = tempfile::tempdir().expect("db");
        write_sources(repo.path(), &["a", "b", "c", "d", "e", "f", "g", "h"]);
        let mut indexer = disk_indexer(repo.path(), db.path());
        full_index(&mut indexer).expect("baseline full index");
        let (c, f) = {
            let conn = indexer.storage().get_connection();
            let embedding = seed_embedding(conn);
            seed_history_for_path(conn, embedding, "src/c.rs");
            seed_history_for_path(conn, embedding, "src/f.rs");
            (
                id_at(conn, "src/c.rs").expect("c"),
                id_at(conn, "src/f.rs").expect("f"),
            )
        };
        write_sources(repo.path(), &["i", "j"]);
        full_index_with(&mut indexer, workers_opts(workers)).expect("full index");
        let ids = ids_by_path(indexer.storage().get_connection());
        assert_eq!(ids.get("src/c.rs"), Some(&c), "workers {workers}: c kept");
        assert_eq!(ids.get("src/f.rs"), Some(&f), "workers {workers}: f kept");
        let high_water = c.max(f);
        let others: Vec<i64> = ids
            .iter()
            .filter(|(p, _)| p.as_str() != "src/c.rs" && p.as_str() != "src/f.rs")
            .map(|(_, id)| *id)
            .collect();
        let expected: Vec<i64> = (1..=others.len() as i64).map(|k| high_water + k).collect();
        assert_eq!(
            others, expected,
            "workers {workers}: new ids ascend in sorted path order from H + 1"
        );
        runs.push(ids);
    }
    assert_eq!(runs[0], runs[1], "1 and 4 workers give the same ids");
}

/// D9: a history-referenced legacy `src\a.rs` record is adopted by id; its
/// path becomes `src/a.rs` and it carries the new symbols.
#[test]
fn full_index__referenced_backslash_path__adopted_with_same_id() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let legacy = {
        let conn = indexer.storage().get_connection();
        conn.execute(
            "UPDATE project_files SET file_path = 'src\\a.rs' WHERE file_path = 'src/a.rs'",
            [],
        )
        .expect("legacy path");
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "src\\a.rs");
        id_at(conn, "src/a.rs").expect("legacy a")
    };

    full_index(&mut indexer).expect("full index");

    let conn = indexer.storage().get_connection();
    let ids = id_paths(conn);
    assert_eq!(ids.get(&legacy).map(String::as_str), Some("src/a.rs"));
    assert_eq!(status_of(conn, legacy), "OK");
    let twins: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE replace(file_path, '\\', '/') = 'src/a.rs'",
            [],
            |r| r.get(0),
        )
        .expect("twins");
    assert_eq!(twins, 1, "one record for the path");
    let a_fn: i64 = conn
        .query_row(
            "SELECT file_id FROM project_symbols WHERE symbol_name = 'a_fn'",
            [],
            |r| r.get(0),
        )
        .expect("a_fn");
    assert_eq!(a_fn, legacy);
}

/// M7 on the slash-variant arm: the legacy `src\b.rs` record is adopted after
/// the batch inserted `src/a.rs` and its symbol, so the connection's last
/// insert rowid is not the pinned id; `b_fn` must still use the pinned id.
#[test]
fn full_index__backslash_path_adopted_after_an_insert__symbols_use_pinned_id() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let legacy = {
        let conn = indexer.storage().get_connection();
        conn.execute(
            "UPDATE project_files SET file_path = 'src\\b.rs' WHERE file_path = 'src/b.rs'",
            [],
        )
        .expect("legacy path");
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "src\\b.rs");
        id_at(conn, "src/b.rs").expect("legacy b")
    };

    full_index(&mut indexer).expect("full index");

    let conn = indexer.storage().get_connection();
    let symbol_file = |name: &str| -> (i64, i64) {
        conn.query_row(
            "SELECT id, file_id FROM project_symbols WHERE symbol_name = ?1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("symbol")
    };
    let (a_symbol, a_file) = symbol_file("a_fn");
    assert_ne!(a_file, legacy, "src/a.rs was inserted under a new id");
    assert_ne!(
        a_symbol, legacy,
        "precondition: the last insert before the adoption is not the pinned id"
    );
    assert_eq!(symbol_file("b_fn").1, legacy, "b_fn uses the pinned id");
    assert_eq!(
        id_paths(conn).get(&legacy).map(String::as_str),
        Some("src/b.rs")
    );
}

/// DoD-4 (§3.3, D2, R4): a retained record the run did not rewrite is
/// tombstoned when its file is gone and byte-identical when it is present
/// (existence judged with `/`); a later CI-gates pass re-adopts the workflow
/// record by id; env_schema picks `.env.example` over a preserved
/// `.env.dist` record.
#[test]
fn full_index__unrediscovered_referenced_rows__tombstoned_or_kept() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "gone"]);
    write(
        repo.path(),
        WORKFLOW,
        "name: ci\non: push\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n",
    );
    write(repo.path(), "tools/script.zzz", "present, never indexed\n");
    write(
        repo.path(),
        "cfg/settings.zzz",
        "present under a legacy path\n",
    );
    write(repo.path(), ".env.dist", "FIXTURE_DIST=\n");
    write(repo.path(), ".env.example", "FIXTURE_KEY=\n");
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let legacy_rows = [
        WORKFLOW,
        "tools/script.zzz",
        "cfg\\settings.zzz",
        "src\\legacy_gone.rs",
        ".env.dist",
    ];
    {
        let conn = indexer.storage().get_connection();
        for path in legacy_rows {
            conn.execute(
                "INSERT INTO project_files (file_path, language, content_hash, parser_version, parse_status, last_indexed_at) \
                 VALUES (?1, 'Other', 'h', '1', 'OK', 'then')",
                [path],
            )
            .expect("retained record");
        }
        let embedding = seed_embedding(conn);
        for path in legacy_rows.iter().copied().chain(["src/gone.rs"]) {
            seed_history_for_path(conn, embedding, path);
        }
    }
    std::fs::remove_file(repo.path().join("src/gone.rs")).expect("delete gone.rs");
    let (before_rows, ids) = {
        let conn = indexer.storage().get_connection();
        (file_rows(conn), id_paths(conn))
    };
    let map_before = history_map(indexer.storage().get_connection());

    full_index(&mut indexer).expect("full index");

    let conn = indexer.storage().get_connection();
    let after_rows = file_rows(conn);
    for gone in ["src/gone.rs", "src\\legacy_gone.rs"] {
        let id = id_of(&ids, gone);
        assert_eq!(status_of(conn, id), "DELETED", "{gone} is tombstoned");
    }
    for kept in [
        WORKFLOW,
        "tools/script.zzz",
        "cfg\\settings.zzz",
        ".env.dist",
    ] {
        let id = id_of(&ids, kept);
        assert_eq!(
            after_rows.get(&id),
            before_rows.get(&id),
            "{kept} is byte-identical at core finalize"
        );
    }
    assert_eq!(history_map(conn), map_before, "history identity unchanged");

    let workflow = id_of(&ids, WORKFLOW);
    indexer.extract_ci_gates().expect("ci gates");
    indexer.extract_env_schema().expect("env schema");
    let conn = indexer.storage().get_connection();
    assert_eq!(
        id_at(conn, WORKFLOW),
        Some(workflow),
        "workflow re-adopted by id"
    );
    let gate_files: BTreeSet<i64> = {
        let mut stmt = conn
            .prepare("SELECT DISTINCT ci_file_id FROM ci_gates")
            .expect("gates");
        stmt.query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("gate files")
    };
    assert_eq!(
        gate_files,
        BTreeSet::from([workflow]),
        "gates use the kept id"
    );
    let decl_paths: BTreeSet<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT pf.file_path FROM env_declarations d \
                 JOIN project_files pf ON pf.id = d.source_file_id",
            )
            .expect("declarations");
        stmt.query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("declaration paths")
    };
    assert_eq!(decl_paths, BTreeSet::from([".env.example".to_string()]));
    assert_eq!(
        history_map(conn),
        map_before,
        "history identity after the passes"
    );
}

/// D15: two discovered files with one normalized key (a literal `src\a.rs`
/// next to `src/a.rs`, possible on Unix only) refuse the run before the clear.
#[cfg(unix)]
#[test]
fn full_index__duplicate_discovered_keys__refused_before_any_write() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    std::fs::write(repo.path().join("src\\a.rs"), "pub fn twin_fn() {}\n").expect("twin");
    let before = snapshot_of(&indexer);

    let err = full_index(&mut indexer)
        .expect_err("duplicate keys refuse the run")
        .to_string();

    let after = snapshot_of(&indexer);
    assert!(
        after == before,
        "nothing may change ({err}); changed: {:?}",
        changed_tables(&before, &after)
    );
    assert!(
        err.contains("share the path key `src/a.rs`") && err.contains("Nothing was changed"),
        "{err}"
    );
}

/// D15: enrichment passes reuse a retained record stored with `\`
/// separators instead of inserting a `/` duplicate.
#[test]
fn index_docs__retained_backslash_docs_row__reuses_the_id() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a"]);
    write(
        repo.path(),
        "docs/ARCHITECTURE.md",
        "# Architecture\n\nText.\n",
    );
    write(
        repo.path(),
        WORKFLOW,
        "name: ci\non: push\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n",
    );
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let (docs, workflow) = {
        let conn = indexer.storage().get_connection();
        for path in ["docs\\ARCHITECTURE.md", ".github\\workflows\\ci.yml"] {
            conn.execute(
                "INSERT INTO project_files (file_path, language, content_hash, parser_version, parse_status, last_indexed_at) \
                 VALUES (?1, 'Other', 'h', '1', 'OK', 'then')",
                [path],
            )
            .expect("legacy record");
        }
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "docs\\ARCHITECTURE.md");
        seed_history_for_path(conn, embedding, ".github\\workflows\\ci.yml");
        let ids = id_paths(conn);
        (
            id_of(&ids, "docs\\ARCHITECTURE.md"),
            id_of(&ids, ".github\\workflows\\ci.yml"),
        )
    };
    full_index(&mut indexer).expect("full index");
    let records_before = rows(indexer.storage().get_connection(), "project_files");

    indexer.index_docs().expect("docs");
    indexer.extract_ci_gates().expect("ci gates");

    let conn = indexer.storage().get_connection();
    assert_eq!(
        rows(conn, "project_files"),
        records_before,
        "no duplicate record was inserted"
    );
    let doc_file: i64 = conn
        .query_row(
            "SELECT d.file_id FROM project_docs d JOIN project_files pf ON pf.id = d.file_id \
             WHERE replace(pf.file_path, '\\', '/') = 'docs/ARCHITECTURE.md'",
            [],
            |r| r.get(0),
        )
        .expect("architecture doc");
    assert_eq!(doc_file, docs, "the doc uses the retained id");
    let gate_file: i64 = conn
        .query_row("SELECT DISTINCT ci_file_id FROM ci_gates", [], |r| r.get(0))
        .expect("gate file");
    assert_eq!(gate_file, workflow, "the gates use the retained id");
}

/// D15: the incremental update branch keeps the three enrichment columns.
#[test]
fn upsert_batch_rows__update_branch__preserves_enrichment_columns() {
    let db = tempfile::tempdir().expect("db");
    let mut storage = StorageManager::init(&db.path().join("ledger.db")).expect("storage");
    insert_batch(
        &mut storage,
        &[lock_file("src/a.rs".to_string())],
        &[vec![]],
        &[vec![]],
    )
    .expect("seed");
    storage
        .get_connection()
        .execute(
            "UPDATE project_files SET service_name = 'svc', last_touched_at = 't', last_contributor = 'c'",
            [],
        )
        .expect("enrich");
    let id = id_at(storage.get_connection(), "src/a.rs").expect("a");
    let mut fresh = lock_file("src/a.rs".to_string());
    fresh.content_hash = Some("h2".to_string());
    upsert_batch(&mut storage, &[fresh], &[vec![]], &[vec![]]).expect("update");
    let row: (i64, String, String, String, String) = storage
        .get_connection()
        .query_row(
            "SELECT id, content_hash, service_name, last_touched_at, last_contributor FROM project_files",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .expect("row");
    assert_eq!(
        row,
        (
            id,
            "h2".to_string(),
            "svc".to_string(),
            "t".to_string(),
            "c".to_string()
        )
    );
}

/// §3.2: full-index adoption resets the three enrichment columns, so an
/// adopted record equals a freshly inserted one.
#[test]
fn adopted_row__enrichment_columns_reset() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let id = {
        let conn = indexer.storage().get_connection();
        conn.execute(
            "UPDATE project_files SET service_name = 'svc', last_touched_at = 't', last_contributor = 'c'",
            [],
        )
        .expect("enrich");
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "src/a.rs");
        id_at(conn, "src/a.rs").expect("a")
    };
    full_index(&mut indexer).expect("full index");
    let row: (i64, Option<String>, Option<String>, Option<String>) = indexer
        .storage()
        .get_connection()
        .query_row(
            "SELECT id, service_name, last_touched_at, last_contributor FROM project_files \
             WHERE file_path = 'src/a.rs'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("row");
    assert_eq!(row, (id, None, None, None));
}

/// Spec §2: the 13 `project_files` columns this track classifies. A new
/// column must be classified (adopt, keep or reset) before this passes.
#[test]
fn project_files__columns__are_all_classified() {
    let db = tempfile::tempdir().expect("db");
    let storage = StorageManager::init(&db.path().join("ledger.db")).expect("storage");
    let mut stmt = storage
        .get_connection()
        .prepare("SELECT name FROM pragma_table_info('project_files') ORDER BY cid")
        .expect("table info");
    let names: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .expect("rows")
        .collect::<rusqlite::Result<_>>()
        .expect("names");
    assert_eq!(
        names,
        [
            "id",
            "file_path",
            "language",
            "content_hash",
            "git_blob_oid",
            "file_size",
            "mtime_ns",
            "parser_version",
            "parse_status",
            "last_indexed_at",
            "service_name",
            "last_touched_at",
            "last_contributor",
        ]
    );
}

// ---- Phase 3: concurrent writers ----------------------------------------------

/// D22: the env schema resolves the `.env.example` record inside its single
/// write transaction, so a clear plus a full batch that reuses the freed id
/// between `read_inputs()` and `write()` cannot attach the declarations to
/// another file.
#[test]
fn env_schema__concurrent_clear_and_id_reuse__declarations_stay_on_the_env_example_row() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    write(
        repo.path(),
        ".env.example",
        "FIXTURE_KEY=\nFIXTURE_OTHER=\n",
    );
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    indexer.extract_env_schema().expect("first env schema pass");
    let example = id_at(indexer.storage().get_connection(), ".env.example").expect("example");

    let env = crate::index::env_schema::EnvSchemaIndexer::new(
        indexer.storage(),
        repo.path().to_path_buf(),
    );
    let inputs = env.read_inputs().expect("read inputs");
    {
        let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8");
        let mut other =
            StorageManager::init_staging(&db.path().join("ledger.db"), root).expect("other");
        clear_project_data(&mut other).expect("concurrent clear");
        let count = usize::try_from(example).expect("small id");
        let files: Vec<ProjectFile> = (1..=count)
            .map(|i| lock_file(format!("src/z{i:02}.rs")))
            .collect();
        insert_batch(
            &mut other,
            &files,
            &vec![vec![]; count],
            &vec![vec![]; count],
        )
        .expect("concurrent full batch");
        let ids = id_paths(other.get_connection());
        assert!(
            ids.get(&example).is_some_and(|p| p != ".env.example"),
            "the freed id {example} now names another file: {ids:?}"
        );
    }

    let stats = env.write(inputs).expect("write");

    assert_eq!(stats.dotenv_declarations, 2);
    let conn = indexer.storage().get_connection();
    let decl_paths: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT pf.file_path FROM env_declarations d \
                 JOIN project_files pf ON pf.id = d.source_file_id ORDER BY d.var_name",
            )
            .expect("declarations");
        stmt.query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("paths")
    };
    assert_eq!(decl_paths, [".env.example", ".env.example"]);
}

fn hooked_opts(hook: crate::index::worker_pool::BeforeParse) -> IndexRunOpts {
    IndexRunOpts {
        workers: 1,
        parse: ParseOptions {
            before_parse: Some(hook),
            ..ParseOptions::default()
        },
    }
}

/// §3.5 clause 4 (D18): a writer that commits between the clear and the first
/// batch takes an id above everything visible; the full batch re-reads the
/// floor and allocates above it. The helper writes a path the run never
/// discovers.
#[test]
fn full_index__incremental_writer_between_clear_and_first_flush__disjoint_path() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b", "c"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let pinned = {
        let conn = indexer.storage().get_connection();
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "src/a.rs");
        id_at(conn, "src/a.rs").expect("a")
    };
    let helper_id = Arc::new(std::sync::Mutex::new(None::<i64>));
    let helper_out = helper_id.clone();
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let db_path = db.path().join("ledger.db");
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8");
    let hook: crate::index::worker_pool::BeforeParse = Arc::new(move |_path: &Utf8Path| {
        if fired.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut helper = StorageManager::init_staging(&db_path, root.clone()).expect("helper");
        upsert_batch(
            &mut helper,
            &[lock_file("zz/helper.rs".to_string())],
            &[vec![]],
            &[vec![]],
        )
        .expect("helper batch commits");
        *helper_out.lock().expect("lock") = id_at(helper.get_connection(), "zz/helper.rs");
    });

    full_index_with(&mut indexer, hooked_opts(hook)).expect("full index");

    let helper = helper_id
        .lock()
        .expect("lock")
        .expect("the helper committed");
    let conn = indexer.storage().get_connection();
    let ids = ids_by_path(conn);
    assert_eq!(ids.get("zz/helper.rs"), Some(&helper), "helper row kept");
    assert_eq!(ids.get("src/a.rs"), Some(&pinned), "pinned id kept");
    assert!(helper > pinned, "the helper allocated above the floor");
    for path in ["src/b.rs", "src/c.rs"] {
        let id = ids[path];
        assert!(
            id > helper,
            "{path} took {id}, not above the helper's {helper}: {ids:?}"
        );
    }
}

/// `src/a.rs` in the overlap fixture: binds `HashMap` (`src/b.rs` binds
/// `BTreeMap`), so binding ownership is distinguishable per file.
const OVERLAP_A: &str =
    "use std::collections::HashMap;\n\npub fn a_fn(m: &HashMap<u32, u32>) -> usize { m.len() }\n";

/// §3.2b (D13): the production incremental index on another connection
/// inserts `src/a.rs` while the legacy `src\a.rs` record is pinned. The full
/// batch keeps one record per normalized path under the pinned id, or refuses
/// by name when history also references the concurrent duplicate, leaving
/// the post-helper state exactly as it was. Each file carries a distinct
/// binding, so ownership of symbols and bindings is checked by join.
#[rstest::rstest]
#[case::unreferenced_duplicate(false, false)]
#[case::history_referenced_duplicate(true, false)]
#[case::history_referenced_duplicate_uppercase_table(true, true)]
fn full_index__incremental_writer_between_clear_and_first_flush__overlapping_path(
    #[case] reference_duplicate: bool,
    #[case] uppercase: bool,
) {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write(repo.path(), "src/a.rs", OVERLAP_A);
    write(
        repo.path(),
        "src/b.rs",
        "use std::collections::BTreeMap;\n\npub fn b_fn(m: &BTreeMap<u32, u32>) -> usize { m.len() }\n",
    );
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let pinned = {
        let conn = indexer.storage().get_connection();
        conn.execute(
            "UPDATE project_files SET file_path = 'src\\a.rs' WHERE file_path = 'src/a.rs'",
            [],
        )
        .expect("legacy path");
        let embedding = seed_embedding(conn);
        seed_history_for_path(conn, embedding, "src\\a.rs");
        id_at(conn, "src/a.rs").expect("legacy a")
    };
    // UNVERIFIED-9: `load_existing_files` keys records by the `/` path, so the
    // incremental re-indexes the retained file (and creates the twin) only
    // when its content changed.
    write(
        repo.path(),
        "src/a.rs",
        &format!("{OVERLAP_A}// changed after the legacy record\n"),
    );
    if uppercase {
        uppercase_history_table(db.path());
    }
    let map_before = history_map(indexer.storage().get_connection());
    let twin = Arc::new(std::sync::Mutex::new(None::<(i64, i64)>));
    let twin_out = twin.clone();
    let post_helper = Arc::new(std::sync::Mutex::new(None::<Snapshot>));
    let post_helper_out = post_helper.clone();
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (repo_dir, db_dir) = (repo.path().to_path_buf(), db.path().to_path_buf());
    let hook: crate::index::worker_pool::BeforeParse = Arc::new(move |_path: &Utf8Path| {
        if fired.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut helper = second_indexer(&repo_dir, &db_dir);
        helper
            .incremental_index()
            .expect("helper incremental index");
        drop(helper);
        let side = open_db(&db_dir);
        let legacy: Option<i64> = side
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src\\a.rs'",
                [],
                |r| r.get(0),
            )
            .optional()
            .expect("legacy lookup");
        let fresh: Option<i64> = side
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src/a.rs'",
                [],
                |r| r.get(0),
            )
            .optional()
            .expect("fresh lookup");
        if let (Some(legacy), Some(fresh)) = (legacy, fresh) {
            if reference_duplicate {
                let embedding = embedding_id(&side);
                seed_history_for_id(&side, embedding, fresh);
            }
            *twin_out.lock().expect("lock") = Some((legacy, fresh));
        }
        *post_helper_out.lock().expect("lock") = Some(table_snapshot(&side));
    });

    let result = full_index_with(&mut indexer, hooked_opts(hook));

    let (legacy, duplicate) = twin
        .lock()
        .expect("lock")
        .expect("both slash twins existed before the hook returned");
    assert_eq!(legacy, pinned);
    assert_ne!(duplicate, pinned);
    let conn = indexer.storage().get_connection();
    if reference_duplicate {
        let err = result
            .expect_err("a history-referenced duplicate is refused")
            .to_string();
        assert!(
            err.contains(&format!(
                "refused to merge file records {pinned} and {duplicate}"
            )),
            "{err}"
        );
        // The refused batch rolled back: both records, the history links and
        // every dependent row are exactly as the helper left them.
        let after = table_snapshot(conn);
        let helper_state = post_helper
            .lock()
            .expect("lock")
            .take()
            .expect("post-helper snapshot");
        assert!(
            after == helper_state,
            "refusal changed state: {:?}",
            changed_tables(&helper_state, &after)
        );
        let ids = id_paths(conn);
        assert_eq!(ids.get(&pinned).map(String::as_str), Some("src\\a.rs"));
        assert_eq!(ids.get(&duplicate).map(String::as_str), Some("src/a.rs"));
        let referenced: BTreeSet<i64> = history_map(conn).keys().copied().collect();
        assert!(
            referenced.contains(&pinned) && referenced.contains(&duplicate),
            "both history links survive: {referenced:?}"
        );
        return;
    }
    if let Err(err) = result {
        panic!("full index with a concurrent duplicate: {err}");
    }
    let doubled: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM (SELECT replace(file_path, '\\', '/') AS k FROM project_files \
             GROUP BY k HAVING COUNT(*) > 1)",
            [],
            |r| r.get(0),
        )
        .expect("doubled keys");
    assert_eq!(doubled, 0, "one record per normalized path");
    assert_eq!(id_at(conn, "src/a.rs"), Some(pinned), "the pinned id won");
    assert!(
        !id_paths(conn).contains_key(&duplicate),
        "the concurrent duplicate is gone"
    );
    for (symbol, path) in [("a_fn", "src/a.rs"), ("b_fn", "src/b.rs")] {
        let owners: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT pf.file_path FROM project_symbols s JOIN project_files pf ON pf.id = s.file_id \
                     WHERE s.symbol_name = ?1",
                )
                .expect("owners");
            stmt.query_map([symbol], |r| r.get(0))
                .expect("rows")
                .collect::<rusqlite::Result<_>>()
                .expect("owners")
        };
        assert_eq!(owners, [path], "{symbol} is owned once, by {path}");
    }
    for (binding, path) in [("HashMap", "src/a.rs"), ("BTreeMap", "src/b.rs")] {
        let owners: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT pf.file_path FROM file_bindings b JOIN project_files pf ON pf.id = b.file_id \
                     WHERE b.bound_name = ?1",
                )
                .expect("binding owners");
            stmt.query_map([binding], |r| r.get(0))
                .expect("rows")
                .collect::<rusqlite::Result<_>>()
                .expect("binding owners")
        };
        assert_eq!(owners, [path], "binding {binding} is owned once, by {path}");
    }
    let stray: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_bindings WHERE file_id NOT IN (SELECT id FROM project_files)",
            [],
            |r| r.get(0),
        )
        .expect("stray bindings");
    assert_eq!(stray, 0, "no binding on a removed record");
    assert_eq!(history_map(conn), map_before, "history unchanged");
}

/// D8: a writer that starts while the clear transaction is open waits (busy
/// handler observed) and succeeds after the clear commits.
#[test]
fn upsert_batch__waits_behind_the_clear_transaction() {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a", "b"]);
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let (blocked_tx, blocked_rx) = std::sync::mpsc::channel::<()>();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in = calls.clone();
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8");
    let db_path = db.path().join("ledger.db");
    let helper = std::thread::spawn(move || {
        let mut storage = StorageManager::init_staging(&db_path, root).expect("helper storage");
        let attempt = Instant::now();
        storage
            .get_connection_mut()
            .busy_handler(Some(move |_count: i32| {
                if calls_in.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = blocked_tx.send(());
                }
                if attempt.elapsed() > Duration::from_secs(15) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(1));
                true
            }))
            .expect("busy handler");
        ready_tx.send(()).expect("helper ready");
        go_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the clear started");
        upsert_batch(
            &mut storage,
            &[lock_file("zz/waiter.rs".to_string())],
            &[vec![]],
            &[vec![]],
        )
        .map_err(|e| e.to_string())
    });
    ready_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("helper storage opened before the run");
    let blocked_rx = std::sync::Mutex::new(blocked_rx);
    let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_in = seen.clone();
    let hook: ClearFault = Arc::new(move |_conn: &rusqlite::Connection| {
        go_tx.send(()).expect("start the helper");
        let blocked = blocked_rx
            .lock()
            .expect("lock")
            .recv_timeout(Duration::from_secs(10))
            .is_ok();
        seen_in.store(blocked, Ordering::SeqCst);
        Ok(())
    });

    let run = full_index_with_clear_fault(&mut indexer, IndexRunOpts::default(), hook);
    let helper = helper.join().expect("helper thread");

    assert!(
        seen.load(Ordering::SeqCst),
        "the helper was blocked by the open clear transaction"
    );
    assert!(calls.load(Ordering::SeqCst) >= 1, "busy handler ran");
    run.expect("the full index succeeds");
    helper.expect("the helper succeeds after the clear commits");
    assert!(id_at(indexer.storage().get_connection(), "zz/waiter.rs").is_some());
}

// ---- Phase 3: lock window (D14, D19, DoD-12) --------------------------------

#[derive(Clone, Copy, Debug)]
enum Contender {
    UpsertBatch,
    IncrementalIndex,
}

/// Runs one contender write on its own connection; `prepare` installs a busy
/// handler first. Returns the result and the time from `go` to completion.
fn run_contender(
    contender: Contender,
    repo: &Path,
    db_dir: &Path,
    prepare: impl FnOnce(&mut rusqlite::Connection),
    go: impl FnOnce(),
) -> (std::result::Result<(), String>, Duration) {
    let mut indexer = second_indexer(repo, db_dir);
    prepare(indexer.storage_mut().get_connection_mut());
    go();
    let start = Instant::now();
    let result = match contender {
        Contender::UpsertBatch => upsert_batch(
            indexer.storage_mut(),
            &[lock_file("zz/contender.rs".to_string())],
            &[vec![]],
            &[vec![]],
        ),
        Contender::IncrementalIndex => indexer.incremental_index().map(|_| ()),
    };
    (result.map_err(|e| e.to_string()), start.elapsed())
}

/// DoD-12: with 20 000 history rows, the hook's writer (production
/// `upsert_batch` or `incremental_index()`) is observed blocked by a 500-file
/// full batch and then succeeds. Records `T_free`, `T_obs`, `W`, holds and
/// `R_free`/`R_contended`; prints `CHUNK REQUIRED` on the plan's trigger.
#[rstest::rstest]
#[case::upsert_batch(Contender::UpsertBatch)]
#[case::incremental_index(Contender::IncrementalIndex)]
fn insert_batch_pinned__hook_writer_is_blocked_then_succeeds__records_hold_times(
    #[case] contender: Contender,
) {
    let repo = tempfile::tempdir().expect("contender repo");
    write_sources(repo.path(), &["c0", "c1", "c2"]);

    // R_free: the contender alone.
    let free_db = tempfile::tempdir().expect("free db");
    drop(lock_window_fixture(free_db.path()));
    let (free, r_free) = run_contender(contender, repo.path(), free_db.path(), |_| {}, || {});
    free.expect("uncontended contender");

    // T_free: the writer alone.
    let t_db = tempfile::tempdir().expect("t db");
    let mut t_storage = lock_window_fixture(t_db.path());
    let (files, symbols, bindings) = lock_window_batch("src");
    let start = Instant::now();
    insert_batch(&mut t_storage, &files, &symbols, &bindings).expect("free batch");
    let t_free = start.elapsed();
    drop(t_storage);

    // Contended run.
    let db = tempfile::tempdir().expect("db");
    let mut storage = lock_window_fixture(db.path());
    BATCH_HOLDS.with(|h| h.borrow_mut().clear());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (blocked_tx, blocked_rx) = std::sync::mpsc::channel::<()>();
    let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let blocked_while_open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let contender_thread = {
        let (repo, db_dir) = (repo.path().to_path_buf(), db.path().to_path_buf());
        let (committed, blocked_while_open, calls) =
            (committed.clone(), blocked_while_open.clone(), calls.clone());
        std::thread::spawn(move || {
            run_contender(
                contender,
                &repo,
                &db_dir,
                move |conn| {
                    let attempt = Instant::now();
                    conn.busy_handler(Some(move |_count: i32| {
                        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            blocked_while_open
                                .store(!committed.load(Ordering::SeqCst), Ordering::SeqCst);
                            let _ = blocked_tx.send(());
                        }
                        if attempt.elapsed() > Duration::from_secs(5) {
                            return false;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                        true
                    }))
                    .expect("busy handler");
                },
                move || {
                    ready_tx.send(()).expect("ready");
                    release_rx
                        .recv_timeout(Duration::from_secs(30))
                        .expect("released");
                },
            )
        })
    };
    ready_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("contender storage opened before the batch");
    let mut pending = Some((release_tx, blocked_rx));
    storage
        .get_connection_mut()
        .update_hook(Some(
            move |action: rusqlite::hooks::Action, _db: &str, table: &str, _rowid: i64| {
                if action == rusqlite::hooks::Action::SQLITE_INSERT
                    && table == "project_files"
                    && let Some((release, blocked)) = pending.take()
                {
                    let _ = release.send(());
                    let _ = blocked.recv_timeout(Duration::from_secs(10));
                }
            },
        ))
        .expect("update hook");
    let start = Instant::now();
    insert_batch(&mut storage, &files, &symbols, &bindings).expect("contended batch");
    let t_obs = start.elapsed();
    committed.store(true, Ordering::SeqCst);
    storage
        .get_connection_mut()
        .update_hook(None::<fn(rusqlite::hooks::Action, &str, &str, i64)>)
        .expect("clear update hook");
    let (contended, r_contended) = contender_thread.join().expect("contender thread");
    let holds = BATCH_HOLDS.with(|h| h.borrow().clone());

    assert!(
        calls.load(Ordering::SeqCst) >= 1,
        "{contender:?}: busy handler ran"
    );
    assert!(
        blocked_while_open.load(Ordering::SeqCst),
        "{contender:?}: the contender was blocked while the batch was open"
    );
    contended.unwrap_or_else(|e| panic!("{contender:?}: contender after the batch: {e}"));
    let mut sorted = holds.clone();
    sorted.sort();
    let max_hold = sorted.last().copied().unwrap_or_default();
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or_default();
    let w = r_contended.saturating_sub(r_free);
    eprintln!(
        "0620 D14 {contender:?}: T_free {t_free:?}, T_obs {t_obs:?}, W {w:?}, \
         R_free {r_free:?}, R_contended {r_contended:?}, holds {} (max {max_hold:?}, median {median:?}), \
         busy calls {}",
        holds.len(),
        calls.load(Ordering::SeqCst)
    );
    eprintln!(
        "0620 D14 {contender:?}: R_contended against the 5 s busy timeout: {:?} of 5s",
        r_contended
    );
    if max_hold >= Duration::from_secs(1) || w >= Duration::from_secs(1) {
        eprintln!("0620 D14 {contender:?}: CHUNK REQUIRED (hold or contended delta >= 1 s)");
    }
}

/// D7: each writer begins its transaction `IMMEDIATE`, so a competing writer
/// holding the lock makes it wait (busy handler observed) and then succeed. A
/// deferred transaction that read first would fail on the upgrade without
/// calling the busy handler. CI gates and LCOV are covered in their own
/// modules (their extract runs another write first).
#[rstest::rstest]
#[case::full_batch(WriterCase::FullBatch)]
#[case::upsert_batch_rows(WriterCase::UpsertBatchRows)]
#[case::watch_apply(WriterCase::WatchApply)]
#[case::docs(WriterCase::Docs)]
#[case::env_schema(WriterCase::EnvSchema)]
fn project_files__writers__wait_for_a_competing_writer(#[case] writer: WriterCase) {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a"]);
    write(repo.path(), "src/new.rs", "pub fn new_fn() {}\n");
    write(repo.path(), "README.md", "# Title\n\nText.\n");
    write(repo.path(), ".env.example", "FIXTURE_KEY=\n");
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    indexer
        .storage()
        .get_connection()
        .execute("DELETE FROM project_symbols WHERE file_id IN (SELECT id FROM project_files WHERE file_path = 'src/new.rs')", [])
        .expect("drop new.rs symbols");
    indexer
        .storage()
        .get_connection()
        .execute(
            "DELETE FROM project_files WHERE file_path = 'src/new.rs'",
            [],
        )
        .expect("drop new.rs so the writer inserts it");
    let (committer, calls) = crate::index::rows::hold_write_lock_until_busy(
        &db.path().join("ledger.db"),
        indexer.storage_mut().get_connection_mut(),
    );

    let (result, path) = match writer {
        WriterCase::FullBatch => (
            insert_batch(
                indexer.storage_mut(),
                &[lock_file("zz/batch.rs".to_string())],
                &[vec![]],
                &[vec![]],
            ),
            "zz/batch.rs",
        ),
        WriterCase::UpsertBatchRows => (
            upsert_batch(
                indexer.storage_mut(),
                &[lock_file("zz/batch.rs".to_string())],
                &[vec![]],
                &[vec![]],
            ),
            "zz/batch.rs",
        ),
        WriterCase::WatchApply => {
            let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8");
            let mut engine =
                crate::index::incremental::IncrementalSyncEngine::new(indexer, root.clone());
            let result = engine
                .process_batch(&crate::watch::batch::WatchBatch::new(vec![
                    crate::watch::batch::WatchEvent {
                        path: root.join("src/new.rs"),
                        kind: crate::watch::batch::WatchEventKind::Create,
                    },
                ]))
                .map(|_| ());
            let seen = committer.join().expect("committer");
            assert_waited(writer, seen, &calls, result);
            assert!(
                id_at(&open_db(db.path()), "src/new.rs").is_some(),
                "{writer:?}: record written"
            );
            return;
        }
        WriterCase::Docs => (indexer.index_docs().map(|_| ()), "README.md"),
        WriterCase::EnvSchema => (indexer.extract_env_schema().map(|_| ()), ".env.example"),
        WriterCase::CiGates | WriterCase::Lcov => unreachable!("covered in their modules"),
    };
    let seen = committer.join().expect("committer");
    assert_waited(writer, seen, &calls, result);
    assert!(
        id_at(indexer.storage().get_connection(), path).is_some(),
        "{writer:?}: record for {path} written"
    );
}

fn assert_waited(writer: WriterCase, seen: bool, calls: &AtomicUsize, result: Result<()>) {
    if let Err(err) = result {
        panic!("{writer:?}: the writer must wait, then succeed: {err}");
    }
    assert!(
        seen && calls.load(Ordering::SeqCst) >= 1,
        "{writer:?}: the busy handler was not called (not an IMMEDIATE begin?)"
    );
}

/// 0620 review P2: a concurrent full index clears the docs or CI-gate parent
/// record and reuses its id while the writer is between resolving the parent
/// and writing its dependent rows. The writer resolves and writes in one
/// `IMMEDIATE` transaction, so the clear-and-reuse waits behind it and no
/// dependent row ever joins to the file that reused the id.
#[rstest::rstest]
#[case::docs(WriterCase::Docs)]
#[case::ci_gates(WriterCase::CiGates)]
fn enrichment_writer__parent_cleared_and_id_reused_mid_write__never_misattaches(
    #[case] writer: WriterCase,
) {
    let repo = tempfile::tempdir().expect("repo");
    let db = tempfile::tempdir().expect("db");
    write_sources(repo.path(), &["a"]);
    write(repo.path(), "README.md", "# Title\n\nSome text.\n");
    write(
        repo.path(),
        WORKFLOW,
        "name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n",
    );
    let mut indexer = disk_indexer(repo.path(), db.path());
    full_index(&mut indexer).expect("baseline full index");
    let run = |indexer: &mut ProjectIndexer| -> Result<()> {
        match writer {
            WriterCase::Docs => indexer.index_docs().map(|_| ()),
            WriterCase::CiGates => indexer.extract_ci_gates().map(|_| ()),
            _ => unreachable!("docs and CI gates only"),
        }
    };
    run(&mut indexer).expect("parent record exists before the race");
    let (parent_path, dependents) = match writer {
        WriterCase::Docs => (
            "README.md",
            "SELECT COUNT(*) FROM project_docs d JOIN project_files pf ON pf.id = d.file_id WHERE pf.file_path = ?1",
        ),
        _ => (
            WORKFLOW,
            "SELECT COUNT(*) FROM ci_gates g JOIN project_files pf ON pf.id = g.ci_file_id WHERE pf.file_path = ?1",
        ),
    };
    let parent = id_at(indexer.storage().get_connection(), parent_path).expect("parent record");

    // The contender: clear the parent's dependents and record, then reuse its
    // id for another file, in one IMMEDIATE transaction on its own connection.
    let db_file = db.path().join("ledger.db");
    let (signal, signals) = std::sync::mpsc::channel::<&'static str>();
    let contender = Arc::new(std::sync::Mutex::new(None::<std::thread::JoinHandle<()>>));
    let contender_slot = contender.clone();
    let first_signal = Arc::new(std::sync::Mutex::new(None::<&'static str>));
    let first_out = first_signal.clone();
    crate::index::rows::ENRICHMENT_WRITE_GAP.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let signal = signal.clone();
            let db_file = db_file.clone();
            let handle = std::thread::spawn(move || {
                let mut conn = Connection::open(&db_file).expect("contender connection");
                let blocked = signal.clone();
                let mut told = false;
                conn.busy_handler(Some(move |attempt: i32| {
                    if !told {
                        told = true;
                        let _ = blocked.send("blocked");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    attempt < 2000
                }))
                .expect("busy handler");
                conn.execute_batch(&format!(
                    "PRAGMA foreign_keys = OFF;
                     BEGIN IMMEDIATE;
                     CREATE TEMP TABLE reuse AS SELECT * FROM main.project_files WHERE id = {parent};
                     UPDATE reuse SET file_path = 'src/new.rs';
                     DELETE FROM main.project_docs WHERE file_id = {parent};
                     DELETE FROM main.ci_gates WHERE ci_file_id = {parent};
                     DELETE FROM main.project_files WHERE id = {parent};
                     INSERT INTO main.project_files SELECT * FROM reuse;
                     COMMIT;"
                ))
                .expect("clear and reuse");
                let _ = signal.send("done");
            });
            *contender_slot.lock().expect("lock") = Some(handle);
            let first = signals
                .recv_timeout(Duration::from_secs(10))
                .expect("contender blocked or finished");
            *first_out.lock().expect("lock") = Some(first);
        }));
    });

    let result = run(&mut indexer);
    let handle = contender
        .lock()
        .expect("lock")
        .take()
        .expect("the writer reached the gap between resolve and write");
    handle.join().expect("contender");
    result.expect("writer");

    let conn = indexer.storage().get_connection();
    assert_eq!(
        id_at(conn, "src/new.rs"),
        Some(parent),
        "{writer:?}: the contender reused the parent id"
    );
    let misattached: i64 = conn
        .query_row(dependents, ["src/new.rs"], |r| r.get(0))
        .expect("misattached rows");
    assert_eq!(
        misattached, 0,
        "{writer:?}: dependent rows joined to the file that reused id {parent}"
    );
    assert_eq!(
        *first_signal.lock().expect("lock"),
        Some("blocked"),
        "{writer:?}: the clear-and-reuse did not wait for the writer's transaction"
    );
}
