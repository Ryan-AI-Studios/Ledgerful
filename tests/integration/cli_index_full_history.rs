//! 0620: the CLI full index on a ledger that has CI outcome history (spec §3.7).
//!
//! Every fixture is a temp git repo with its own `.ledgerful` and a synthetic
//! home; nothing here opens a real `.ledgerful`.

#![allow(non_snake_case)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::common::{git_add_and_commit, isolated_command, setup_git_repo};

const WORKFLOW: &str = ".github/workflows/ci.yml";

/// `<tmp>/repo` (git work tree) and `<tmp>/home` (synthetic home).
struct Fixture {
    tmp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fx = Self { tmp };
        fs::create_dir_all(fx.repo()).expect("repo dir");
        fs::create_dir_all(fx.home()).expect("home dir");
        setup_git_repo(&fx.repo());
        fx
    }

    fn repo(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn db(&self) -> PathBuf {
        self.repo()
            .join(".ledgerful")
            .join("state")
            .join("ledger.db")
    }

    fn write(&self, rel: &str, body: &str) {
        let full = self.repo().join(rel);
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, body).expect("write");
    }

    /// The candidate binary, isolated from host keys and any inherited
    /// `LEDGERFUL_STATE_DIR`.
    fn cli(&self, args: &[&str]) -> (String, String, i32) {
        let mut cmd = isolated_command(env!("CARGO_BIN_EXE_ledgerful"), &self.home());
        cmd.args(args)
            .current_dir(self.repo())
            .env("LEDGERFUL_NON_INTERACTIVE", "1");
        let out = cmd.output().expect("run ledgerful");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap_or(-1),
        )
    }

    fn cli_ok(&self, args: &[&str]) {
        let (stdout, stderr, code) = self.cli(args);
        assert_eq!(
            code,
            0,
            "`ledgerful {}` must succeed; stdout={stdout}; stderr={stderr}",
            args.join(" ")
        );
    }

    fn open(&self) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(self.db()).expect("open ledger.db");
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .expect("foreign keys");
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .expect("pragma");
        assert_eq!(fk, 1, "fixture connection enforces foreign keys");
        conn
    }

    /// Seed with `index --incremental` (state dir created as the repair
    /// fixture does).
    fn seed_index(&self) {
        git_add_and_commit(&self.repo(), "fixture");
        let root = camino::Utf8PathBuf::from_path_buf(self.repo()).expect("utf8 repo");
        ledgerful::state::layout::Layout::new(root.as_path())
            .ensure_state_dir()
            .expect("state dir");
        self.cli_ok(&["index", "--incremental"]);
    }
}

fn file_id(conn: &rusqlite::Connection, path: &str) -> i64 {
    conn.query_row(
        "SELECT id FROM project_files WHERE file_path = ?1",
        [path],
        |r| r.get(0),
    )
    .unwrap_or_else(|e| panic!("no record for {path}: {e}"))
}

/// The fixture embedding id, created on first use (`embeddings` is unique on
/// `(entity_type, entity_id, model_name)`).
fn seed_embedding(conn: &rusqlite::Connection) -> i64 {
    conn.execute(
        "INSERT OR IGNORE INTO embeddings (entity_type, entity_id, content_hash, model_name, dimensions, vector) \
         VALUES ('ci_diff', 'diff-1', 'ch', 'm', 2, X'00000000')",
        [],
    )
    .expect("embedding");
    conn.query_row(
        "SELECT id FROM embeddings WHERE entity_type = 'ci_diff' AND entity_id = 'diff-1' AND model_name = 'm'",
        [],
        |r| r.get(0),
    )
    .expect("embedding id")
}

fn seed_history(conn: &rusqlite::Connection, embedding: i64, file_id: i64, job: &str) {
    conn.execute(
        "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
         VALUES (?1, ?2, ?3, 'gha', 'pass', 'abc')",
        rusqlite::params![embedding, file_id, job],
    )
    .expect("history row");
}

type HistoryJoin = Vec<(String, String, String, String, String)>;

/// The `verify/ci_predictor.rs` join.
fn history_join(conn: &rusqlite::Connection) -> HistoryJoin {
    let mut stmt = conn
        .prepare(
            "SELECT pf.file_path, h.job_name, h.platform, h.outcome, h.commit_hash \
             FROM ci_outcome_history h JOIN project_files pf ON h.ci_file_id = pf.id ORDER BY h.id",
        )
        .expect("join");
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .expect("rows")
    .collect::<rusqlite::Result<_>>()
    .expect("join")
}

/// History id → normalized path (`None` = no record).
fn history_map(conn: &rusqlite::Connection) -> BTreeMap<i64, Option<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT h.ci_file_id, pf.file_path FROM ci_outcome_history h \
             LEFT JOIN project_files pf ON pf.id = h.ci_file_id",
        )
        .expect("history map");
    stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?.map(|p| p.replace('\\', "/")),
        ))
    })
    .expect("rows")
    .collect::<rusqlite::Result<_>>()
    .expect("history map")
}

fn symbol_count(conn: &rusqlite::Connection, name: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM project_symbols WHERE symbol_name = ?1",
        [name],
        |r| r.get(0),
    )
    .expect("symbol count")
}

/// Seeded ledger with history on `src/lib.rs` and the workflow record, then a
/// changed tree (`fresh_fn` added, `gone_fn` removed). Returns the join and
/// the history map before the full run.
fn history_fixture(fx: &Fixture) -> (HistoryJoin, BTreeMap<i64, Option<String>>) {
    fx.write("src/lib.rs", "pub fn keep_fn() {}\n\npub fn gone_fn() {}\n");
    fx.write(
        WORKFLOW,
        "name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n",
    );
    fx.seed_index();
    let conn = fx.open();
    let has_workflow: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE file_path = ?1",
            [WORKFLOW],
            |r| r.get(0),
        )
        .expect("workflow count");
    if has_workflow == 0 {
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parser_version, parse_status, last_indexed_at) \
             VALUES (?1, 'YAML', 'h', 1, '1', 'OK', '2026-01-01T00:00:00Z')",
            [WORKFLOW],
        )
        .expect("workflow record");
    }
    let embedding = seed_embedding(&conn);
    seed_history(&conn, embedding, file_id(&conn, "src/lib.rs"), "lib-job");
    seed_history(&conn, embedding, file_id(&conn, WORKFLOW), "ci-job");
    let history: i64 = conn
        .query_row("SELECT COUNT(*) FROM ci_outcome_history", [], |r| r.get(0))
        .expect("history count");
    assert!(history > 0, "history seeded");
    let before = (history_join(&conn), history_map(&conn));
    drop(conn);
    fx.write("src/fresh.rs", "pub fn fresh_fn() {}\n");
    fx.write("src/lib.rs", "pub fn keep_fn() {}\n");
    before
}

fn assert_history_run(fx: &Fixture, args: &[&str]) {
    let (join_before, map_before) = history_fixture(fx);
    assert_eq!(join_before.len(), 2, "the join sees both history rows");

    fx.cli_ok(args);

    let conn = fx.open();
    assert_eq!(history_join(&conn), join_before, "history join unchanged");
    assert_eq!(
        history_map(&conn),
        map_before,
        "history id -> path unchanged"
    );
    assert_eq!(symbol_count(&conn, "fresh_fn"), 1, "fresh_fn indexed");
    assert_eq!(symbol_count(&conn, "gone_fn"), 0, "gone_fn removed");
}

/// DoD-2: plain `index` (a full index) succeeds with CI history present.
#[test]
fn index_full__ci_history_present__succeeds() {
    let fx = Fixture::new();
    assert_history_run(&fx, &["index"]);
}

/// DoD-2: `index --full --analyze-graph` succeeds with CI history present.
#[test]
fn index_full_analyze_graph__ci_history_present__succeeds() {
    let fx = Fixture::new();
    assert_history_run(&fx, &["index", "--full", "--analyze-graph"]);
}

/// DoD-10 (D16): no new source record is needed (history references every
/// source path), so the docs insert is the only allocation; it must land
/// above a dangling history id. 0620 review P1: also with the history table
/// spelled `CI_OUTCOME_HISTORY`.
#[rstest::rstest]
fn index_full__zero_new_source_rows__enrichment_insert_stays_above_dangling_id(
    #[values(false, true)] uppercase: bool,
) {
    let fx = Fixture::new();
    fx.write("src/a.rs", "pub fn a_fn() {}\n");
    fx.write("src/b.rs", "pub fn b_fn() {}\n");
    fx.write("README.md", "# Fixture\n\nText.\n");
    fx.seed_index();
    let dangling = {
        let conn = fx.open();
        let embedding = seed_embedding(&conn);
        for path in ["src/a.rs", "src/b.rs"] {
            seed_history(&conn, embedding, file_id(&conn, path), "src-job");
        }
        let highest: i64 = conn
            .query_row("SELECT MAX(id) FROM project_files", [], |r| r.get(0))
            .expect("highest id");
        drop(conn);
        let side = rusqlite::Connection::open(fx.db()).expect("side connection");
        side.execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("foreign keys off");
        let fk: i64 = side
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .expect("pragma");
        assert_eq!(fk, 0, "the dangling id is seeded with foreign keys off");
        let embedding = seed_embedding(&side);
        seed_history(&side, embedding, highest + 1, "dangling-job");
        if uppercase {
            side.execute_batch(
                "ALTER TABLE ci_outcome_history RENAME TO ci_outcome_history_tmp;
                 ALTER TABLE ci_outcome_history_tmp RENAME TO CI_OUTCOME_HISTORY;",
            )
            .expect("case-variant history table");
        }
        highest + 1
    };
    let map_before = history_map(&fx.open());
    assert_eq!(map_before.get(&dangling), Some(&None));

    fx.cli_ok(&["index"]);

    let conn = fx.open();
    let readme = file_id(&conn, "README.md");
    assert!(
        readme > dangling,
        "the docs record took {readme}, not above the dangling history id {dangling}"
    );
    assert_eq!(
        history_map(&conn),
        map_before,
        "history id -> path unchanged"
    );
}
