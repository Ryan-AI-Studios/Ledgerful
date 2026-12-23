//! 0733: each condition of the skip and of the record.

use super::*;
use crate::index::call_graph::CallGraphBuilder;
use crate::state::migrations::get_migrations;
use crate::state::storage::StorageManager;
use std::fs;
use tempfile::TempDir;

const PROGRAM: &str = "1.0.0 abc 10 20";
const CONTENT: &str = "pub fn a() {}\n";

fn flags() -> RunFlags {
    RunFlags {
        incremental: true,
        ..RunFlags::default()
    }
}

fn stats() -> StepStats {
    StepStats {
        entrypoints: EntrypointStats {
            entrypoints: 7,
            ..EntrypointStats::default()
        },
        call_graph: CallGraphStats {
            total_edges: 11,
            resolved_edges: 11,
            unresolved_edges: 0,
            ambiguous_edges: 0,
            files_processed: 1,
            files_skipped: 0,
        },
        routes: RouteStats {
            total_routes: 13,
            frameworks_detected: vec!["axum".to_string()],
            files_processed: 1,
            files_skipped: 0,
            partial: false,
        },
        data_models: DataModelStats {
            total_models: 17,
            files_processed: 1,
            files_skipped: 0,
            partial: false,
        },
        observability: ObservabilityStats {
            total_patterns: 19,
            error_handling_patterns: 0,
            telemetry_patterns: 0,
            files_processed: 1,
            files_skipped: 0,
            partial: false,
        },
    }
}

fn hash(content: &str) -> String {
    blake3::hash(content.as_bytes()).to_hex().to_string()
}

/// One indexed source file with a built graph and one row in each table.
struct Fixture {
    repo: TempDir,
    storage: StorageManager,
}

impl Fixture {
    fn new() -> Self {
        let repo = tempfile::tempdir().expect("repo");
        fs::create_dir_all(repo.path().join("src")).expect("src");
        fs::write(repo.path().join("src/a.rs"), CONTENT).expect("write");
        let mut conn = Connection::open_in_memory().expect("open");
        get_migrations().to_latest(&mut conn).expect("migrate");
        let storage = StorageManager::init_from_conn(conn);
        let fixture = Self { repo, storage };
        fixture.sql(&format!(
            "INSERT INTO project_files (id, file_path, content_hash, parse_status, last_indexed_at) \
             VALUES (1, 'src/a.rs', '{}', 'OK', 't1'); \
             INSERT INTO project_symbols (id, file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
             VALUES (1, 1, 'a', 'a', 'Function', 't1'); \
             INSERT INTO project_topology (dir_path, role, last_indexed_at) VALUES ('src', 'SOURCE', 't1');",
            hash(CONTENT)
        ));
        CallGraphBuilder::new(&fixture.storage, fixture.repo.path().to_path_buf())
            .build()
            .expect("call graph");
        for table in TABLES {
            derived_rows::replace_table(fixture.conn(), table, None, |_| Ok(())).expect("table");
        }
        fixture.sql(
            "INSERT INTO api_routes (method, path_pattern, handler_file_id, framework, last_indexed_at) \
             VALUES ('GET', '/a', 1, 'axum', 't5'); \
             INSERT INTO data_models (model_name, model_file_id, language, last_indexed_at) \
             VALUES ('A', 1, 'Rust', 't5'); \
             INSERT INTO observability_patterns (file_id, last_indexed_at) VALUES (1, 't5'); \
             INSERT INTO structural_edges (id, caller_symbol_id, caller_file_id) VALUES (5, 1, 1);",
        );
        fixture
    }

    fn recorded() -> Self {
        let fixture = Self::new();
        assert!(fixture.record(), "the fixture is not recorded");
        fixture
    }

    fn conn(&self) -> &Connection {
        self.storage.get_connection()
    }

    fn sql(&self, sql: &str) {
        self.conn().execute_batch(sql).expect("sql");
    }

    fn begin(&self) -> Pending {
        begin(self.conn(), flags(), Some(PROGRAM))
            .expect("begin")
            .expect("pending")
    }

    fn finish(&self, pending: &Pending) -> bool {
        finish(self.conn(), self.repo.path(), pending, &stats())
    }

    fn record(&self) -> bool {
        let pending = self.begin();
        self.finish(&pending)
    }

    fn decide(&self) -> Result<StepStats, String> {
        decide(self.conn(), self.repo.path(), flags(), Some(PROGRAM))
    }

    fn has_record(&self) -> bool {
        self.conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM index_metadata WHERE key = ?1)",
                [KEY],
                |row| row.get(0),
            )
            .expect("record")
    }
}

fn assert_runs(change: &str, reason: &str) {
    let fixture = Fixture::recorded();
    fixture.sql(change);
    match fixture.decide() {
        Ok(_) => panic!("skipped after: {change}"),
        Err(found) => assert!(found.contains(reason), "{change}: {found}"),
    }
}

fn assert_skips(change: &str) {
    let fixture = Fixture::recorded();
    fixture.sql(change);
    let found = fixture.decide();
    assert!(found.is_ok(), "{change}: {found:?}");
}

#[test]
fn nothing_changed_is_a_skip_with_the_stored_numbers() {
    let found = Fixture::recorded().decide().expect("skip");
    assert_eq!(
        serde_json::to_value(found).expect("json"),
        serde_json::to_value(stats()).expect("json")
    );
}

#[test]
fn each_option_that_asks_for_the_steps_makes_them_run() {
    let fixture = Fixture::recorded();
    let cases = [
        RunFlags::default(),
        RunFlags {
            full: true,
            ..flags()
        },
        RunFlags {
            analyze_graph: true,
            ..flags()
        },
        RunFlags {
            scip: true,
            ..flags()
        },
        RunFlags {
            auto_scip: true,
            ..flags()
        },
    ];
    for case in cases {
        let found = decide(fixture.conn(), fixture.repo.path(), case, Some(PROGRAM));
        assert!(
            found.is_err_and(|reason| reason.contains("options")),
            "{case:?}"
        );
    }
}

#[test]
fn an_unknown_program_stores_and_skips_nothing() {
    let fixture = Fixture::recorded();
    let found = decide(fixture.conn(), fixture.repo.path(), flags(), None);
    assert!(found.is_err_and(|reason| reason.contains("cannot be identified")));
    let pending = begin(fixture.conn(), flags(), None).expect("begin");
    assert!(pending.is_none());
    assert!(!fixture.has_record());
}

#[test]
fn another_program_build_makes_the_steps_run() {
    let fixture = Fixture::recorded();
    let found = decide(
        fixture.conn(),
        fixture.repo.path(),
        flags(),
        Some("1.0.0 abc 10 21"),
    );
    assert!(found.is_err_and(|reason| reason.contains("inputs")));
}

#[test]
fn a_run_without_a_record_runs_the_steps() {
    assert_runs(
        "DELETE FROM index_metadata WHERE key = 'derived_steps_done'",
        "no complete run",
    );
}

#[test]
fn a_changed_source_row_makes_the_steps_run() {
    for change in [
        "UPDATE project_files SET content_hash = 'other'",
        "UPDATE project_files SET parse_status = 'DELETED'",
        "UPDATE project_files SET last_indexed_at = 't2'",
        "UPDATE project_files SET file_path = 'src/b.rs'",
        "INSERT INTO project_files (file_path, last_indexed_at) VALUES ('src/new.rs', 't1')",
    ] {
        assert_runs(change, "inputs");
    }
}

#[test]
fn a_row_of_another_file_changes_nothing() {
    assert_skips(
        "INSERT INTO project_files (file_path, last_indexed_at) VALUES ('README.md', 't9'); \
         INSERT INTO project_files (file_path, last_indexed_at) VALUES ('.github/workflows/ci.yml', 't9')",
    );
}

#[test]
fn a_new_call_graph_generation_makes_the_steps_run() {
    assert_runs(
        "INSERT INTO index_metadata (key, value) VALUES ('call_graph_generation', 'g2')",
        "inputs",
    );
}

#[test]
fn only_the_generated_directories_of_the_topology_count() {
    assert_runs(
        "INSERT INTO project_topology (dir_path, role, last_indexed_at) VALUES ('gen', 'GENERATED', 't1')",
        "inputs",
    );
    assert_skips("UPDATE project_topology SET last_indexed_at = 't2', id = id + 100");
    assert_skips(
        "INSERT INTO project_topology (dir_path, role, last_indexed_at) VALUES ('lib', 'SOURCE', 't2')",
    );
}

#[test]
fn each_changed_output_makes_the_steps_run() {
    for change in [
        // The count alone.
        "INSERT INTO api_routes (method, path_pattern, handler_file_id, framework, last_indexed_at) \
         VALUES ('GET', '/b', 1, 'axum', 't0')",
        "INSERT INTO data_models (model_name, model_file_id, language, last_indexed_at) \
         VALUES ('B', 1, 'Rust', 't0')",
        "INSERT INTO observability_patterns (file_id, last_indexed_at) VALUES (1, 't0')",
        "INSERT INTO structural_edges (id, caller_symbol_id, caller_file_id) VALUES (1, 1, 1)",
        // The newest row alone.
        "UPDATE api_routes SET last_indexed_at = 't6'",
        "UPDATE data_models SET last_indexed_at = 't6'",
        "UPDATE observability_patterns SET last_indexed_at = 't6'",
        "UPDATE structural_edges SET id = 9",
        "UPDATE project_symbols SET last_indexed_at = 't6'",
    ] {
        assert_runs(change, "tables changed");
    }
}

#[test]
fn a_call_graph_that_is_not_complete_makes_the_steps_run() {
    assert_runs(
        "DELETE FROM index_metadata WHERE key = 'call_graph_built'",
        "call graph is not complete",
    );
}

#[test]
fn a_marked_or_untracked_table_makes_the_steps_run() {
    for table in ["api_routes", "data_models", "observability_patterns"] {
        assert_runs(
            &format!(
                "INSERT INTO index_metadata (key, value) VALUES ('derived_rows_missing:{table}', '1')"
            ),
            &format!("{table} is marked"),
        );
        assert_runs(
            &format!("DELETE FROM index_metadata WHERE key = 'derived_rows_tracked:{table}'"),
            &format!("{table} is marked or not tracked"),
        );
    }
}

#[test]
fn a_state_that_cannot_be_read_runs_the_steps() {
    assert_runs("DROP TABLE project_topology", "cannot be read");
    assert_runs(
        "UPDATE index_metadata SET value = '{' WHERE key = 'derived_steps_done'",
        "cannot be read",
    );
}

#[test]
fn begin_deletes_the_record_and_a_scip_run_stores_none() {
    for case in [
        RunFlags {
            scip: true,
            ..flags()
        },
        RunFlags {
            auto_scip: true,
            ..flags()
        },
    ] {
        let fixture = Fixture::recorded();
        let pending = begin(fixture.conn(), case, Some(PROGRAM)).expect("begin");
        assert!(pending.is_none(), "{case:?}");
        assert!(!fixture.has_record(), "{case:?}");
    }
    let fixture = Fixture::recorded();
    let _pending = fixture.begin();
    assert!(!fixture.has_record(), "a run that stops leaves a record");
}

#[test]
fn a_run_during_which_the_index_changed_is_not_recorded() {
    let fixture = Fixture::new();
    let pending = fixture.begin();
    fixture.sql("UPDATE project_files SET last_indexed_at = 't2'");
    assert!(!fixture.finish(&pending));
    assert!(!fixture.has_record());
}

#[test]
fn a_file_without_the_indexed_text_is_not_recorded() {
    let fixture = Fixture::new();
    fs::write(fixture.repo.path().join("src/a.rs"), "pub fn b() {}\n").expect("write");
    assert!(!fixture.record(), "edited file");
    fs::remove_file(fixture.repo.path().join("src/a.rs")).expect("remove");
    assert!(!fixture.record(), "unreadable file");
    assert!(!fixture.has_record());
}

#[test]
fn a_file_changed_without_a_changed_row_makes_the_steps_run() {
    let fixture = Fixture::recorded();
    // Same size: with its old time the index does not see it.
    fs::write(fixture.repo.path().join("src/a.rs"), "pub fn b() {}\n").expect("write");
    let reason = fixture.decide().expect_err("skipped");
    assert!(reason.contains("differs from its indexed text"), "{reason}");
}

#[test]
fn a_deleted_file_does_not_stop_the_record() {
    let fixture = Fixture::new();
    fixture.sql(
        "INSERT INTO project_files (file_path, content_hash, parse_status, last_indexed_at) \
         VALUES ('src/gone.rs', 'h', 'DELETED', 't1')",
    );
    assert!(fixture.record());
    assert!(fixture.decide().is_ok());
}

#[test]
fn the_canonical_spelling_of_a_path_is_the_one_compared_with_disk() {
    let fixture = Fixture::new();
    fixture.sql(
        "INSERT INTO project_files (file_path, content_hash, last_indexed_at) \
         VALUES ('src\\a.rs', 'old', 't1')",
    );
    assert!(fixture.record());
}
