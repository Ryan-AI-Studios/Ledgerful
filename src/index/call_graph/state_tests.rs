//! 0715: the call graph state after each writer.

use super::*;
use crate::config::model::Config;
use crate::index::call_graph::builder::BEFORE_WRITE_LOCK;
use crate::index::incremental::IncrementalSyncEngine;
use crate::index::orchestrator::ProjectIndexer;
use crate::state::storage::StorageManager;
use crate::state::storage_cozo::CozoStorage;
use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
use camino::Utf8PathBuf;
use std::fs;
use std::time::Duration;

const UTIL: &str = "pub fn helper() {}\n";
const UTIL_EDITED: &str = "pub fn helper() {\n    let _edited = 1;\n}\n";
const OTHER: &str = "pub fn caller() {\n    crate::util::helper();\n}\n";

struct Fixture {
    repo: tempfile::TempDir,
    state: tempfile::TempDir,
}

impl Fixture {
    /// Two source files with one call between them: its only edge.
    fn new() -> Self {
        let fixture = Self {
            repo: tempfile::tempdir().expect("repo"),
            state: tempfile::tempdir().expect("state"),
        };
        fs::create_dir_all(fixture.repo.path().join("src")).expect("src");
        fixture.write("src/lib.rs", "mod other;\nmod util;\n");
        fixture.write("src/util.rs", UTIL);
        fixture.write("src/other.rs", OTHER);
        fixture
    }

    fn write(&self, path: &str, content: &str) {
        fs::write(self.repo.path().join(path), content).expect("write");
    }

    fn db(&self) -> std::path::PathBuf {
        self.state.path().join("ledger.db")
    }

    fn root(&self) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(self.repo.path().to_path_buf()).expect("utf8")
    }

    fn indexer(&self) -> ProjectIndexer {
        let storage = StorageManager::init(&self.db()).expect("storage");
        ProjectIndexer::new(storage, self.root(), Config::default())
    }

    fn built(&self) -> ProjectIndexer {
        let mut indexer = self.indexer();
        indexer.full_index().expect("full index");
        indexer.build_call_graph().expect("build");
        assert_eq!(state(&indexer), CallGraphState::Complete);
        assert_eq!(edges(&indexer), 1);
        indexer
    }
}

fn state(indexer: &ProjectIndexer) -> CallGraphState {
    call_graph_state(indexer.storage().get_connection()).expect("state")
}

fn edges(indexer: &ProjectIndexer) -> i64 {
    indexer
        .storage()
        .get_connection()
        .query_row("SELECT COUNT(*) FROM structural_edges", [], |row| {
            row.get(0)
        })
        .expect("edges")
}

fn execute(indexer: &ProjectIndexer, sql: &str) {
    indexer
        .storage()
        .get_connection()
        .execute_batch(sql)
        .expect("sql");
}

#[test]
fn a_project_without_a_graph_is_never_built() {
    let fixture = Fixture::new();
    let mut indexer = fixture.indexer();
    assert_eq!(state(&indexer), CallGraphState::NeverBuilt);
    indexer.full_index().expect("full index");
    assert_eq!(state(&indexer), CallGraphState::NeverBuilt);
}

#[test]
fn edges_without_the_key_are_incomplete() {
    let fixture = Fixture::new();
    let indexer = fixture.built();
    execute(
        &indexer,
        "DELETE FROM index_metadata WHERE key IN ('call_graph_built', 'call_graph_build_ms')",
    );
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
}

#[test]
fn a_graph_of_older_resolution_rules_is_incomplete_until_built_again() {
    let fixture = Fixture::new();
    let indexer = fixture.built();
    execute(
        &indexer,
        "UPDATE index_metadata SET value = '2' WHERE key = 'call_graph_built'",
    );
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
    indexer.build_call_graph().expect("build");
    assert_eq!(state(&indexer), CallGraphState::Complete);
}

#[test]
fn a_project_without_calls_is_complete() {
    let fixture = Fixture::new();
    fixture.write("src/other.rs", "pub fn caller() {}\n");
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    indexer.build_call_graph().expect("build");
    assert_eq!(edges(&indexer), 0);
    assert_eq!(state(&indexer), CallGraphState::Complete);
}

#[test]
fn indexing_a_file_again_leaves_the_graph_incomplete_even_without_edges() {
    let fixture = Fixture::new();
    let mut indexer = fixture.built();
    fixture.write("src/util.rs", UTIL_EDITED);
    indexer.incremental_index().expect("incremental");
    assert_eq!(edges(&indexer), 0);
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
    // A full index clears the tables; the recorded duration stays.
    indexer.full_index().expect("full index");
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
}

#[test]
fn a_deleted_file_leaves_the_graph_incomplete() {
    let fixture = Fixture::new();
    let mut indexer = fixture.built();
    fs::remove_file(fixture.repo.path().join("src/util.rs")).expect("remove");
    indexer.incremental_index().expect("incremental");
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
}

#[test]
fn a_renamed_file_leaves_the_graph_incomplete() {
    let fixture = Fixture::new();
    let mut indexer = fixture.built();
    fs::rename(
        fixture.repo.path().join("src/util.rs"),
        fixture.repo.path().join("src/helpers.rs"),
    )
    .expect("rename");
    indexer.incremental_index().expect("incremental");
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
}

fn watch(fixture: &Fixture, indexer: ProjectIndexer, path: &str) -> IncrementalSyncEngine {
    let mut storage = indexer.into_storage();
    storage.set_cozo(Some(
        CozoStorage::new(&std::path::PathBuf::from("")).expect("cozo"),
    ));
    let root = fixture.root();
    let indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, root.clone());
    engine
        .process_batch(&WatchBatch::new(vec![WatchEvent {
            path: root.join(path),
            kind: WatchEventKind::Modify,
        }]))
        .expect("watch batch");
    engine
}

#[test]
fn watch_leaves_the_graph_incomplete() {
    let fixture = Fixture::new();
    let indexer = fixture.built();
    fixture.write("src/util.rs", UTIL_EDITED);
    let engine = watch(&fixture, indexer, "src/util.rs");
    assert_eq!(state(&engine.indexer), CallGraphState::Incomplete);
}

#[test]
fn edges_stored_by_watch_without_a_build_are_incomplete() {
    let fixture = Fixture::new();
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    let engine = watch(&fixture, indexer, "src/other.rs");
    assert!(edges(&engine.indexer) > 0);
    assert_eq!(state(&engine.indexer), CallGraphState::Incomplete);
}

#[test]
fn a_failed_build_leaves_the_graph_incomplete() {
    let fixture = Fixture::new();
    let mut indexer = fixture.built();
    fixture.write("src/util.rs", UTIL_EDITED);
    indexer.incremental_index().expect("incremental");
    execute(
        &indexer,
        "CREATE TRIGGER refuse_edges BEFORE INSERT ON structural_edges \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    );
    indexer.build_call_graph().expect_err("build must fail");
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
}

/// Another writer commits between the read and the write lock of a build, for
/// the first `times` attempts.
fn interrupt_builds(db: std::path::PathBuf, times: usize) {
    let mut left = times;
    BEFORE_WRITE_LOCK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            if left > 0 {
                left -= 1;
                let conn = rusqlite::Connection::open(&db).expect("other writer");
                crate::index::rows::forget_call_graph_build(&conn).expect("forget");
            }
        }));
    });
}

fn stop_interrupting() {
    BEFORE_WRITE_LOCK.with(|hook| *hook.borrow_mut() = None);
}

#[test]
fn a_build_that_is_overtaken_once_starts_over() {
    let fixture = Fixture::new();
    let indexer = fixture.built();
    interrupt_builds(fixture.db(), 1);
    let stats = indexer.build_call_graph();
    stop_interrupting();
    assert_eq!(stats.expect("build").total_edges, 1);
    assert_eq!(state(&indexer), CallGraphState::Complete);
}

#[test]
fn a_build_that_is_overtaken_twice_keeps_the_old_edges_and_no_key() {
    let fixture = Fixture::new();
    let indexer = fixture.built();
    interrupt_builds(fixture.db(), 2);
    let stats = indexer.build_call_graph();
    stop_interrupting();
    assert_eq!(stats.expect("build").total_edges, 0);
    assert_eq!(edges(&indexer), 1);
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
}

#[test]
fn an_unreadable_code_file_prevents_the_key() {
    let fixture = Fixture::new();
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    drop(indexer);
    fs::remove_file(fixture.repo.path().join("src/other.rs")).expect("remove");
    // A new indexer holds no cached source.
    let indexer = fixture.indexer();
    indexer.build_call_graph().expect("build");
    assert_ne!(state(&indexer), CallGraphState::Complete);
}

#[test]
fn cached_source_that_the_index_no_longer_holds_is_not_used() {
    let fixture = Fixture::new();
    // This indexer keeps the source it read: `caller` calls `helper`.
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    // Another process indexes a version without the call before the build starts.
    fixture.write("src/other.rs", "pub fn caller() {}\n");
    fixture.indexer().incremental_index().expect("other writer");

    indexer.build_call_graph().expect("build");
    assert_eq!(edges(&indexer), 0);
    assert_eq!(state(&indexer), CallGraphState::Complete);
}

#[test]
fn a_build_restores_the_entry_points_of_files_indexed_again() {
    let fixture = Fixture::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    let mut indexer = fixture.built();
    let main_kind = |indexer: &ProjectIndexer| -> String {
        indexer
            .storage()
            .get_connection()
            .query_row(
                "SELECT entrypoint_kind FROM project_symbols WHERE symbol_name = 'main'",
                [],
                |row| row.get(0),
            )
            .expect("main")
    };
    assert_eq!(main_kind(&indexer), "ENTRYPOINT");

    fixture.write("src/main.rs", "fn main() {\n    let _edited = 1;\n}\n");
    indexer.incremental_index().expect("incremental");
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
    indexer.build_call_graph().expect("build");
    assert_eq!(state(&indexer), CallGraphState::Complete);
    assert_eq!(main_kind(&indexer), "ENTRYPOINT");
}

#[test]
fn a_utf16_caller_is_read_like_the_indexer_reads_it() {
    let fixture = Fixture::new();
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(OTHER.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(fixture.repo.path().join("src/other.rs"), bytes).expect("utf16");
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    drop(indexer);
    let indexer = fixture.indexer();
    indexer.build_call_graph().expect("build");
    assert_eq!(edges(&indexer), 1);
    assert_eq!(state(&indexer), CallGraphState::Complete);
}

#[test]
fn a_hook_attempt_that_stops_before_its_commit_is_not_repeated() {
    let fixture = Fixture::new();
    let mut indexer = fixture.built();
    let budget = Duration::from_secs(9);
    let claim = |indexer: &ProjectIndexer| {
        claim_post_commit_rebuild(indexer.storage().get_connection(), budget).expect("claim")
    };
    set_build_ms(indexer.storage().get_connection(), 10).expect("duration");
    assert!(!claim(&indexer), "a complete graph is left alone");

    fixture.write("src/util.rs", UTIL_EDITED);
    indexer.incremental_index().expect("incremental");
    assert!(claim(&indexer));
    // The attempt stops here: no build, no commit.
    assert_eq!(state(&indexer), CallGraphState::Incomplete);
    assert_eq!(
        build_ms(indexer.storage().get_connection()).expect("read"),
        Some(9_000)
    );
    assert!(!claim(&indexer), "the next hook must not start a build");
}

#[test]
fn the_hook_does_not_start_without_a_short_recorded_duration() {
    let fixture = Fixture::new();
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    let conn = indexer.storage().get_connection();
    let budget = Duration::from_secs(9);
    assert!(!claim_post_commit_rebuild(conn, budget).expect("never built"));
    set_build_ms(conn, 3_001).expect("duration");
    assert!(!claim_post_commit_rebuild(conn, budget).expect("too slow"));
    set_build_ms(conn, 3_000).expect("duration");
    assert!(claim_post_commit_rebuild(conn, budget).expect("a third"));
}

/// The fixture with one test linked to `util.rs`, and the link built.
fn with_test_link() -> (Fixture, ProjectIndexer) {
    let fixture = Fixture::new();
    fixture.write("src/util_tests.rs", "#[test]\nfn checks_it() {}\n");
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    assert!(links_missing(&indexer));
    indexer.extract_test_mappings().expect("links");
    assert!(!links_missing(&indexer));
    assert_eq!(links(&indexer), 1);
    (fixture, indexer)
}

fn links_missing(indexer: &ProjectIndexer) -> bool {
    crate::index::test_links::are_missing(indexer.storage().get_connection())
}

fn links(indexer: &ProjectIndexer) -> i64 {
    indexer
        .storage()
        .get_connection()
        .query_row("SELECT COUNT(*) FROM test_mapping", [], |row| row.get(0))
        .expect("links")
}

#[test]
fn a_deleted_or_renamed_file_leaves_links_to_tests_missing() {
    for new_name in [None, Some("src/helpers.rs")] {
        let (fixture, mut indexer) = with_test_link();
        let old = fixture.repo.path().join("src/util.rs");
        match new_name {
            None => fs::remove_file(old).expect("remove"),
            Some(name) => fs::rename(old, fixture.repo.path().join(name)).expect("rename"),
        }
        indexer.incremental_index().expect("incremental");
        assert!(links_missing(&indexer), "{new_name:?}");
        indexer.extract_test_mappings().expect("links");
        assert!(!links_missing(&indexer), "{new_name:?}");
    }
}

#[test]
fn watch_leaves_links_to_tests_missing() {
    let (fixture, indexer) = with_test_link();
    fixture.write("src/util.rs", UTIL_EDITED);
    let engine = watch(&fixture, indexer, "src/util.rs");
    assert!(links_missing(&engine.indexer));
}

#[test]
fn a_build_of_links_that_is_overtaken_starts_over_once() {
    for (times, built) in [(1, true), (2, false)] {
        let (fixture, indexer) = with_test_link();
        interrupt_builds(fixture.db(), times);
        let stats = indexer.extract_test_mappings();
        stop_interrupting();
        assert_eq!(stats.expect("build").total_mappings, usize::from(built));
        // The old link stays when the build gives up.
        assert_eq!(links(&indexer), 1);
        assert_eq!(links_missing(&indexer), !built);
    }
}

#[test]
fn links_are_not_built_from_cached_source_that_the_index_no_longer_holds() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.repo.path().join("tests")).expect("tests");
    let importing = |name: &str| format!("use demo::{name};\n\n#[test]\nfn checks_it() {{}}\n");
    fixture.write("tests/api.rs", &importing("helper"));
    // This indexer keeps the source it read.
    let mut indexer = fixture.indexer();
    indexer.full_index().expect("full index");
    fixture.write("tests/api.rs", &importing("caller"));
    fixture.indexer().incremental_index().expect("other writer");

    indexer.extract_test_mappings().expect("links");
    let evidence: Vec<String> = indexer
        .storage()
        .get_connection()
        .prepare("SELECT evidence FROM test_mapping WHERE mapping_kind = 'IMPORT'")
        .expect("query")
        .query_map([], |row| row.get(0))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("evidence");
    assert_eq!(evidence, ["import: caller"]);
}
