#![allow(non_snake_case)]

use camino::Utf8Path;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

use crate::common::{run_cli, setup_git_repo};

/// Hermetic populated index via binary spawn only — no process CWD mutation.
fn populated_index_root(tmp: &tempfile::TempDir) -> camino::Utf8PathBuf {
    let root = Utf8Path::from_path(tmp.path()).expect("utf8 tempdir");
    setup_git_repo(tmp.path());
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(
        root.join("src").join("lib.rs"),
        "pub fn repair_preview_target() {}\n",
    )
    .expect("lib.rs");
    ledgerful::state::layout::Layout::new(root)
        .ensure_state_dir()
        .expect("state dir");
    let (stdout, stderr, code) = run_cli(tmp.path(), &["index", "--incremental"]);
    assert_eq!(
        code, 0,
        "incremental index must succeed; stdout={stdout}; stderr={stderr}"
    );
    root.to_path_buf()
}

fn ledger_db(root: &Utf8Path) -> std::path::PathBuf {
    root.join(".ledgerful")
        .join("state")
        .join("ledger.db")
        .into_std_path_buf()
}

type KeyValueRows = Vec<(String, String)>;

fn snapshot_repair_tables(db: &Path) -> (KeyValueRows, KeyValueRows) {
    let conn = rusqlite::Connection::open(db).expect("open ledger.db");
    let mut meta_stmt = conn
        .prepare("SELECT key, value FROM index_metadata ORDER BY key")
        .expect("prepare metadata");
    let meta: Vec<(String, String)> = meta_stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query metadata")
        .collect::<Result<_, _>>()
        .expect("collect metadata");
    let mut files_stmt = conn
        .prepare("SELECT file_path, parse_status FROM project_files ORDER BY file_path")
        .expect("prepare project_files");
    let files: Vec<(String, String)> = files_stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query project_files")
        .collect::<Result<_, _>>()
        .expect("collect project_files");
    (meta, files)
}

fn assert_no_shadow(root: &Utf8Path) {
    let state = root.join(".ledgerful").join("state");
    assert!(
        !state.join("ledger_shadow.db").exists(),
        "preview must not create ledger_shadow.db"
    );
    assert!(
        !state.join("ledger_shadow.cozo").exists(),
        "preview must not create ledger_shadow.cozo"
    );
}

fn parse_preview(
    stdout: &str,
    stderr: &str,
    code: i32,
    require_empty_stderr: bool,
) -> serde_json::Value {
    assert_eq!(
        code, 0,
        "preview must exit 0; stdout={stdout}; stderr={stderr}"
    );
    if require_empty_stderr {
        let trimmed = stderr.trim();
        assert!(
            trimmed.is_empty() || trimmed.contains("Ledgerful database auto-migrated"),
            "fresh fixture stderr must be empty (or migration token only): {stderr}"
        );
    }
    assert!(
        stdout.ends_with('\n'),
        "pretty JSON must end with one trailing newline: {stdout:?}"
    );
    assert!(
        stdout.contains('\n'),
        "pretty JSON must be multi-line: {stdout}"
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("entire stdout must parse as one JSON object: {e}; stdout={stdout}");
    });
    assert!(parsed.is_object(), "expected JSON object, got {parsed}");
    assert_eq!(parsed["schemaVersion"], 1, "schemaVersion: {parsed}");
    assert_eq!(parsed["kind"], "indexRepairPreview", "kind: {parsed}");
    assert_eq!(parsed["executed"], false, "executed: {parsed}");
    assert_eq!(parsed["dryRun"], true, "dryRun: {parsed}");
    assert!(parsed.get("ok").is_none(), "ok must be omitted: {parsed}");
    assert_eq!(
        parsed["proposed"],
        serde_json::json!(["force full index", "replace metadata if successful"]),
        "proposed: {parsed}"
    );
    let assessment = parsed
        .get("assessment")
        .and_then(|a| a.as_object())
        .unwrap_or_else(|| panic!("assessment object required: {parsed}"));
    assert!(assessment.contains_key("state"), "state: {parsed}");
    assert!(assessment.contains_key("source"), "source: {parsed}");
    assert!(
        assessment.contains_key("indexedFiles"),
        "indexedFiles: {parsed}"
    );
    assert_eq!(assessment["staleFiles"], 0, "age-only staleFiles: {parsed}");
    assert_eq!(
        assessment["unindexedFiles"], 0,
        "age-only unindexedFiles: {parsed}"
    );
    assert!(
        !assessment.contains_key("emptyDiagnostics"),
        "emptyDiagnostics must be omitted: {parsed}"
    );
    let dumped = serde_json::to_string(&parsed).expect("dump");
    assert!(!dumped.contains(":null"), "never JSON null: {dumped}");
    parsed
}

#[test]
fn index_repair_preview_json__fresh__pretty_envelope_no_writes() {
    let tmp = tempdir().unwrap();
    let root = populated_index_root(&tmp);
    let db = ledger_db(&root);
    let before = snapshot_repair_tables(&db);

    let (stdout, stderr, code) = run_cli(
        tmp.path(),
        &["index", "--repair-metadata", "--dry-run", "--json"],
    );
    let parsed = parse_preview(&stdout, &stderr, code, true);
    assert_eq!(parsed["assessment"]["state"], "FreshPopulated");

    let after = snapshot_repair_tables(&db);
    assert_eq!(
        before, after,
        "preview must not mutate index_metadata/project_files"
    );
    assert_no_shadow(&root);
}

#[test]
fn index_repair_preview_json__missing_last_indexed_at__still_emits_plan() {
    let tmp = tempdir().unwrap();
    let root = populated_index_root(&tmp);
    let db = ledger_db(&root);
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "DELETE FROM index_metadata WHERE key = 'last_indexed_at'",
            [],
        )
        .unwrap();
    }
    let before = snapshot_repair_tables(&db);

    let (stdout, stderr, code) = run_cli(
        tmp.path(),
        &["index", "--repair-metadata", "--dry-run", "--json"],
    );
    let parsed = parse_preview(&stdout, &stderr, code, false);
    let state = parsed["assessment"]["state"]
        .as_str()
        .unwrap_or_else(|| panic!("missing fixture still emits a state: {parsed}"));
    assert!(
        !state.is_empty(),
        "missing fixture still emits a plan (no NeverIndexed requirement): {parsed}"
    );

    let after = snapshot_repair_tables(&db);
    assert_eq!(before, after, "preview must not mutate tables");
    assert_no_shadow(&root);
}

#[test]
fn index_repair_preview_json__corrupt_timestamp__indeterminate_warning() {
    let tmp = tempdir().unwrap();
    let root = populated_index_root(&tmp);
    let db = ledger_db(&root);
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE index_metadata SET value = 'not-a-date' WHERE key = 'last_indexed_at'",
            [],
        )
        .unwrap();
    }
    let before = snapshot_repair_tables(&db);

    let (stdout, stderr, code) = run_cli(
        tmp.path(),
        &["index", "--repair-metadata", "--dry-run", "--json"],
    );
    let parsed = parse_preview(&stdout, &stderr, code, false);
    assert_eq!(parsed["assessment"]["state"], "Indeterminate");
    let warnings = parsed["assessment"]["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("warnings required: {parsed}"));
    assert!(
        warnings.iter().any(|w| w
            .as_str()
            .is_some_and(|s| s.contains("Malformed timestamp"))),
        "corrupt fixture must warn Malformed timestamp: {parsed}"
    );

    let after = snapshot_repair_tables(&db);
    assert_eq!(before, after, "preview must not mutate tables");
    assert_no_shadow(&root);
}

#[test]
fn index_repair_preview_json__future_skew__indeterminate_warning() {
    let tmp = tempdir().unwrap();
    let root = populated_index_root(&tmp);
    let db = ledger_db(&root);
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let updated = conn
            .execute(
                "UPDATE index_metadata SET value = '2099-01-01T00:00:00Z' WHERE key = 'last_indexed_at'",
                [],
            )
            .unwrap();
        assert_eq!(updated, 1, "must rewrite last_indexed_at for skew fixture");
    }
    let before = snapshot_repair_tables(&db);

    let (stdout, stderr, code) = run_cli(
        tmp.path(),
        &["index", "--repair-metadata", "--dry-run", "--json"],
    );
    let parsed = parse_preview(&stdout, &stderr, code, false);
    assert_eq!(parsed["assessment"]["state"], "Indeterminate");
    let warnings = parsed["assessment"]["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("warnings required: {parsed}"));
    assert!(
        warnings.iter().any(|w| {
            w.as_str()
                .is_some_and(|s| s.contains("Future timestamp detected (clock skew)."))
        }),
        "skew fixture must warn clock skew: {parsed}"
    );

    let after = snapshot_repair_tables(&db);
    assert_eq!(before, after, "preview must not mutate tables");
    assert_no_shadow(&root);
}

#[test]
fn index_repair_preview_human__dry_run__locked_sentence() {
    let tmp = tempdir().unwrap();
    let root = populated_index_root(&tmp);
    let db = ledger_db(&root);
    let before = snapshot_repair_tables(&db);

    let (stdout, _stderr, code) = run_cli(tmp.path(), &["index", "--repair-metadata", "--dry-run"]);
    assert_eq!(code, 0, "human dry-run must exit 0; stdout={stdout}");
    assert!(
        stdout.contains("Current metadata state:"),
        "human dry-run must name current state: {stdout}"
    );
    assert!(
        stdout.contains("Would force full index and replace metadata if successful."),
        "human dry-run sentence frozen: {stdout}"
    );
    assert!(
        !stdout.contains("indexRepairPreview"),
        "human path must not print the JSON kind: {stdout}"
    );

    let after = snapshot_repair_tables(&db);
    assert_eq!(before, after, "human preview must not mutate tables");
    assert_no_shadow(&root);
}

// ---------------------------------------------------------------------------
// 0613: an executed repair preserves the signed ledger and every durable table
// ---------------------------------------------------------------------------

/// D7 confirmation sentence (spec §3.5); printed before a `--yes` run.
const D7_PROMPT: &str = "Rebuild the repository index and save a verified backup of the current database? Ledger entries, history, and baselines will be preserved.";

/// Term that appears only in the committed ledger summaries (FTS probe).
const FTS_TERM: &str = "zebracornprobe";

/// A temp fixture: `<tmp>/repo` (git work tree with its own `.ledgerful`) and
/// `<tmp>/home` (synthetic home holding the signing keys), both disposable.
struct LedgerFixture {
    tmp: tempfile::TempDir,
}

impl LedgerFixture {
    fn repo(&self) -> std::path::PathBuf {
        self.tmp.path().join("repo")
    }

    fn home(&self) -> std::path::PathBuf {
        self.tmp.path().join("home")
    }

    fn state(&self) -> std::path::PathBuf {
        self.repo().join(".ledgerful").join("state")
    }

    fn db(&self) -> std::path::PathBuf {
        self.state().join("ledger.db")
    }

    /// Spawn the candidate binary isolated from host keys, templates and any
    /// inherited `LEDGERFUL_STATE_DIR`.
    fn cli(&self, args: &[&str]) -> (String, String, i32) {
        let mut cmd =
            crate::common::isolated_command(env!("CARGO_BIN_EXE_ledgerful"), &self.home());
        cmd.args(args)
            .current_dir(self.repo())
            .env("LEDGERFUL_NON_INTERACTIVE", "1")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_CONFIG_SYSTEM");
        let out = cmd.output().expect("spawn ledgerful");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap_or(-1),
        )
    }

    fn cli_ok(&self, args: &[&str]) -> String {
        let (stdout, stderr, code) = self.cli(args);
        assert_eq!(
            code, 0,
            "ledgerful {args:?} must succeed; stdout={stdout}; stderr={stderr}"
        );
        stdout
    }
}

fn git_in(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_CONFIG_SYSTEM")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const LIB_RS_BEFORE: &str = "use std::collections::HashMap;\n\npub fn keep_fn() -> usize {\n    HashMap::<u8, u8>::new().len()\n}\n\npub fn old_name_fn() -> u8 {\n    1\n}\n";
const LIB_RS_AFTER: &str = "use std::collections::HashMap;\n\npub fn keep_fn() -> usize {\n    HashMap::<u8, u8>::new().len()\n}\n\npub fn renamed_fn() -> u8 {\n    2\n}\n";
const CI_YML: &str = "name: ci\non: [push]\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n";

/// Committed repo + `ledgerful init` inside the temp repo (its hooks go to the
/// temp repo's own `.git`; keys go to the synthetic home).
fn ledger_fixture_repo() -> LedgerFixture {
    let fx = LedgerFixture {
        tmp: tempdir().expect("tempdir"),
    };
    let repo = fx.repo();
    fs::create_dir_all(repo.join("src")).expect("src");
    fs::create_dir_all(repo.join(".github").join("workflows")).expect("workflows");
    fs::create_dir_all(fx.home()).expect("home");
    fs::write(repo.join("src").join("lib.rs"), LIB_RS_BEFORE).expect("lib.rs");
    fs::write(repo.join("src").join("gone.rs"), "pub fn gone_fn() {}\n").expect("gone.rs");
    // Removed before the repair and referenced by no history: its row goes.
    fs::write(
        repo.join("src").join("orphan.rs"),
        "pub fn orphan_fn() {}\n",
    )
    .expect("orphan.rs");
    fs::write(
        repo.join(".github").join("workflows").join("ci.yml"),
        CI_YML,
    )
    .expect("ci.yml");
    git_in(&repo, &["init", "-q"]);
    git_in(&repo, &["config", "user.email", "fixture@example.test"]);
    git_in(&repo, &["config", "user.name", "Fixture"]);
    git_in(&repo, &["config", "commit.gpgsign", "false"]);
    git_in(&repo, &["add", "-A"]);
    git_in(&repo, &["commit", "-qm", "base"]);
    fx.cli_ok(&["init"]);
    fx
}

/// Every row of `table` rendered as a stable string, sorted (order-independent).
fn table_rows(conn: &rusqlite::Connection, table: &str, filter: &str) -> Vec<String> {
    let sql = format!("SELECT * FROM {table} {filter}");
    let mut stmt = conn
        .prepare(&sql)
        .unwrap_or_else(|e| panic!("prepare {sql}: {e}"));
    let cols = stmt.column_count();
    let mut rows: Vec<String> = stmt
        .query_map([], |row| {
            let mut parts = Vec::with_capacity(cols);
            for i in 0..cols {
                let v: rusqlite::types::Value = row.get(i)?;
                parts.push(format!("{v:?}"));
            }
            Ok(parts.join("|"))
        })
        .unwrap_or_else(|e| panic!("query {sql}: {e}"))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|e| panic!("collect {sql}: {e}"));
    rows.sort();
    rows
}

fn file_id(conn: &rusqlite::Connection, path: &str) -> i64 {
    conn.query_row(
        "SELECT id FROM project_files WHERE file_path = ?1",
        [path],
        |row| row.get(0),
    )
    .unwrap_or_else(|e| panic!("project_files row for {path}: {e}"))
}

/// `ci_predictor.rs` history join, as (path, job) pairs sorted.
fn history_join(conn: &rusqlite::Connection) -> Vec<(i64, String, String)> {
    let mut stmt = conn
        .prepare(
            "SELECT h.ci_file_id, pf.file_path, h.job_name FROM ci_outcome_history h \
             JOIN project_files pf ON h.ci_file_id = pf.id ORDER BY h.id",
        )
        .expect("prepare join");
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query join")
        .collect::<Result<_, _>>()
        .expect("collect join")
}

/// Id-free semantic keys of the rebuilt index (spec DoD-3).
type SemanticKeys = (Vec<String>, Vec<String>, Vec<String>);

fn semantic_keys(conn: &rusqlite::Connection, source_paths: &[&str]) -> SemanticKeys {
    let in_list = source_paths
        .iter()
        .map(|p| format!("'{p}'"))
        .collect::<Vec<_>>()
        .join(",");
    let collect = |sql: String| -> Vec<String> {
        let mut stmt = conn.prepare(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let cols = stmt.column_count();
        let mut out: Vec<String> = stmt
            .query_map([], |row| {
                let mut parts = Vec::with_capacity(cols);
                for i in 0..cols {
                    let v: rusqlite::types::Value = row.get(i)?;
                    parts.push(format!("{v:?}"));
                }
                Ok(parts.join("|"))
            })
            .expect("query keys")
            .collect::<Result<_, _>>()
            .expect("collect keys");
        out.sort();
        out
    };
    let files = collect(format!(
        "SELECT file_path, content_hash, parse_status FROM project_files WHERE file_path IN ({in_list})"
    ));
    let symbols = collect(format!(
        "SELECT pf.file_path, s.qualified_name, s.symbol_kind FROM project_symbols s \
         JOIN project_files pf ON s.file_id = pf.id WHERE pf.file_path IN ({in_list})"
    ));
    let bindings = collect(format!(
        "SELECT pf.file_path, b.bound_name, b.source_path, b.binding_kind FROM file_bindings b \
         JOIN project_files pf ON b.file_id = pf.id WHERE pf.file_path IN ({in_list})"
    ));
    (files, symbols, bindings)
}

struct DurableCapture {
    transactions: Vec<String>,
    ledger_entries: Vec<String>,
    chain_head: Vec<String>,
    usage_probe: Vec<String>,
    hotspot_trends: Vec<String>,
    embeddings: Vec<String>,
    ci_outcome_history: Vec<String>,
    user_version: i64,
    history_join: Vec<(i64, String, String)>,
    file_ids: Vec<(i64, String)>,
}

fn capture_durable(conn: &rusqlite::Connection) -> DurableCapture {
    let mut stmt = conn
        .prepare("SELECT id, file_path FROM project_files ORDER BY id")
        .expect("prepare ids");
    let file_ids = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query ids")
        .collect::<Result<_, _>>()
        .expect("collect ids");
    DurableCapture {
        transactions: table_rows(conn, "transactions", ""),
        ledger_entries: table_rows(conn, "ledger_entries", ""),
        chain_head: table_rows(conn, "chain_head", ""),
        usage_probe: table_rows(
            conn,
            "usage_counters",
            "WHERE command_name = 'repair_probe'",
        ),
        hotspot_trends: table_rows(conn, "hotspot_trends", ""),
        embeddings: table_rows(conn, "embeddings", ""),
        ci_outcome_history: table_rows(conn, "ci_outcome_history", ""),
        user_version: conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version"),
        history_join: history_join(conn),
        file_ids,
    }
}

#[test]
fn index_repair_metadata__committed_ledger_and_durable_rows__survive() {
    let fx = ledger_fixture_repo();
    let repo = fx.repo();

    // Baseline index (runs extract_ci_gates → the workflow row) and two commits.
    fx.cli_ok(&["index", "--incremental"]);
    for n in 1..=2 {
        let summary = format!("{FTS_TERM} ledger commit number {n}");
        fx.cli_ok(&[
            "ledger", "atomic", ".", "-c", "FEATURE", "-s", &summary, "-r", "r",
        ]);
    }

    // Seed durable and mixed-table history with rusqlite, then close it.
    let (lib_id, gone_id, ci_id) = {
        let conn = rusqlite::Connection::open(fx.db()).expect("open ledger.db");
        let ci_path = ".github/workflows/ci.yml";
        let ci_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM project_files WHERE file_path = ?1",
                [ci_path],
                |row| row.get(0),
            )
            .expect("ci row count");
        if ci_exists == 0 {
            conn.execute(
                "INSERT INTO project_files (file_path, language, content_hash, file_size, parser_version, parse_status, last_indexed_at) \
                 VALUES (?1, 'YAML', 'h', 1, '1', 'OK', '2026-01-01T00:00:00Z')",
                [ci_path],
            )
            .expect("insert ci row");
        }
        conn.execute(
            "INSERT INTO usage_counters (command_name, count) VALUES ('repair_probe', 7)",
            [],
        )
        .expect("usage probe");
        conn.execute(
            "INSERT INTO hotspot_trends (file_path, score, frequency, complexity, commit_hash, recorded_at) \
             VALUES ('src/lib.rs', 0.5, 2.0, 3.0, 'abc', '2026-01-02T00:00:00Z')",
            [],
        )
        .expect("hotspot probe");
        conn.execute(
            "INSERT INTO embeddings (entity_type, entity_id, content_hash, model_name, dimensions, vector) \
             VALUES ('ci_diff', 'diff-1', 'ch', 'm', 2, X'00000000')",
            [],
        )
        .expect("embedding probe");
        let emb_id = conn.last_insert_rowid();
        let lib_id = file_id(&conn, "src/lib.rs");
        let gone_id = file_id(&conn, "src/gone.rs");
        let ci_id = file_id(&conn, ci_path);
        for (fid, job) in [
            (lib_id, "lib-job"),
            (gone_id, "gone-job"),
            (ci_id, "ci-job"),
        ] {
            conn.execute(
                "INSERT INTO ci_outcome_history (diff_embedding_id, ci_file_id, job_name, platform, outcome, commit_hash) \
                 VALUES (?1, ?2, ?3, 'gha', 'pass', 'abc')",
                rusqlite::params![emb_id, fid, job],
            )
            .expect("history row");
        }
        (lib_id, gone_id, ci_id)
    };

    // Controlled changes between the baseline index and the repair (no index run).
    fs::write(repo.join("src").join("fresh.rs"), "pub fn fresh_fn() {}\n").expect("fresh.rs");
    fs::remove_file(repo.join("src").join("gone.rs")).expect("rm gone.rs");
    let orphan_id = {
        let conn = rusqlite::Connection::open(fx.db()).expect("open ledger.db");
        file_id(&conn, "src/orphan.rs")
    };
    fs::remove_file(repo.join("src").join("orphan.rs")).expect("rm orphan.rs");
    fs::write(repo.join("src").join("lib.rs"), LIB_RS_AFTER).expect("edit lib.rs");
    let (before, ci_row_before) = {
        let conn = rusqlite::Connection::open(fx.db()).expect("open ledger.db");
        conn.execute(
            "DELETE FROM index_metadata WHERE key = 'last_indexed_at'",
            [],
        )
        .expect("delete last_indexed_at");
        let ci_row = table_rows(&conn, "project_files", &format!("WHERE id = {ci_id}"));
        (capture_durable(&conn), ci_row)
    };
    assert!(
        before.ledger_entries.len() >= 2,
        "fixture must hold committed ledger entries: {:?}",
        before.ledger_entries
    );
    assert_eq!(before.chain_head.len(), 1, "fixture must hold a chain head");
    assert_eq!(before.history_join.len(), 3, "three history rows");

    // ── The repair under test ────────────────────────────────────────────
    let repair_started = chrono::Utc::now();
    let (stdout, stderr, code) = fx.cli(&["index", "--repair-metadata", "--yes"]);
    let repair_finished = chrono::Utc::now();
    assert_eq!(
        code, 0,
        "repair must exit 0; stdout={stdout}; stderr={stderr}"
    );
    assert!(
        stdout.contains("Repair successful."),
        "repair must report success: {stdout}"
    );

    let conn = rusqlite::Connection::open(fx.db()).expect("reopen ledger.db");
    let after = capture_durable(&conn);
    // DoD-1 RED point: the signed ledger must survive.
    assert_eq!(
        after.transactions, before.transactions,
        "transactions rows lost or changed by repair"
    );
    assert_eq!(
        after.ledger_entries, before.ledger_entries,
        "ledger_entries rows lost or changed by repair"
    );
    assert_eq!(
        after.chain_head, before.chain_head,
        "chain_head lost or changed by repair"
    );

    // DoD-2: other durable rows and schema version.
    assert_eq!(
        after.usage_probe, before.usage_probe,
        "usage_counters probe"
    );
    assert_eq!(
        after.hotspot_trends, before.hotspot_trends,
        "hotspot_trends"
    );
    assert_eq!(after.embeddings, before.embeddings, "embeddings");
    assert_eq!(
        after.ci_outcome_history, before.ci_outcome_history,
        "ci_outcome_history"
    );
    assert_eq!(after.user_version, before.user_version, "user_version");
    let chain_len: i64 = conn
        .query_row("SELECT length FROM chain_head WHERE id = 1", [], |r| {
            r.get(0)
        })
        .expect("chain length");
    assert!(chain_len >= 2, "chain_head.length >= 2, got {chain_len}");
    let fts_hits: Vec<i64> = {
        let mut stmt = conn
            .prepare("SELECT rowid FROM ledger_fts WHERE ledger_fts MATCH ?1 ORDER BY rowid")
            .expect("fts prepare");
        stmt.query_map([FTS_TERM], |row| row.get(0))
            .expect("fts query")
            .collect::<Result<_, _>>()
            .expect("fts collect")
    };
    let expected_hits: Vec<i64> = {
        let mut stmt = conn
            .prepare("SELECT id FROM ledger_entries WHERE summary LIKE ?1 ORDER BY id")
            .expect("entries prepare");
        stmt.query_map([format!("%{FTS_TERM}%")], |row| row.get(0))
            .expect("entries query")
            .collect::<Result<_, _>>()
            .expect("entries collect")
    };
    assert_eq!(expected_hits.len(), 2, "two committed probe entries");
    assert_eq!(
        fts_hits, expected_hits,
        "FTS MATCH returns the committed entries"
    );
    conn.execute(
        "INSERT INTO ledger_fts(ledger_fts) VALUES('integrity-check')",
        [],
    )
    .expect("ledger_fts integrity-check");

    // DoD-2: prompt text, backup path and backup content.
    assert!(stdout.contains(D7_PROMPT), "D7 prompt printed: {stdout}");
    let backups: Vec<std::path::PathBuf> = fs::read_dir(fx.state())
        .expect("read state")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("ledger.db.") && n.ends_with(".bak"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "exactly one backup: {backups:?}");
    let backup = &backups[0];
    // Compare by file name: the CLI may spell the temp directory differently
    // (e.g. a Windows 8.3 short name) than the test's own path.
    let backup_name = backup
        .file_name()
        .and_then(|n| n.to_str())
        .expect("backup file name");
    let backup_line = stdout
        .lines()
        .find(|l| l.starts_with("Repair successful. Backup: "))
        .unwrap_or_else(|| panic!("stdout names the backup: {stdout}"));
    assert!(
        backup_line.ends_with(backup_name),
        "backup line {backup_line:?} must name {backup_name}"
    );
    {
        let bak = rusqlite::Connection::open_with_flags(
            backup,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open backup");
        let ok: String = bak
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("backup integrity");
        assert_eq!(ok, "ok");
        assert_eq!(
            table_rows(&bak, "ledger_entries", ""),
            before.ledger_entries,
            "backup holds the committed ledger entries"
        );
        assert_eq!(table_rows(&bak, "transactions", ""), before.transactions);
    }
    for entry in fs::read_dir(fx.state()).expect("read state").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with("repair-staging-")
                && !name.starts_with("ledger_shadow.db")
                && !(name.starts_with("ledger.db.") && !name.ends_with(".bak")),
            "no staging, shadow or backup-companion leftovers: {name}"
        );
    }

    // DoD-3: the fresh index reflects the controlled changes.
    let mut paths: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT file_path FROM project_files WHERE parse_status != 'DELETED'")
            .expect("paths");
        stmt.query_map([], |row| row.get(0))
            .expect("paths query")
            .collect::<Result<_, _>>()
            .expect("paths collect")
    };
    paths.sort();
    assert_eq!(
        paths,
        vec![
            ".github/workflows/ci.yml".to_string(),
            "src/fresh.rs".to_string(),
            "src/lib.rs".to_string(),
        ],
        "repaired project_files paths"
    );
    let lib_hash: String = conn
        .query_row(
            "SELECT content_hash FROM project_files WHERE file_path = 'src/lib.rs'",
            [],
            |r| r.get(0),
        )
        .expect("lib hash");
    assert_eq!(
        lib_hash,
        blake3::hash(LIB_RS_AFTER.as_bytes()).to_hex().to_string(),
        "edited file hash refreshed"
    );
    let symbol_names: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT symbol_name FROM project_symbols ORDER BY symbol_name")
            .expect("symbols");
        stmt.query_map([], |row| row.get(0))
            .expect("symbols query")
            .collect::<Result<_, _>>()
            .expect("symbols collect")
    };
    assert!(
        symbol_names.contains(&"fresh_fn".to_string()),
        "{symbol_names:?}"
    );
    assert!(
        symbol_names.contains(&"renamed_fn".to_string()),
        "{symbol_names:?}"
    );
    assert!(
        !symbol_names.contains(&"old_name_fn".to_string()),
        "{symbol_names:?}"
    );
    assert!(
        !symbol_names.contains(&"gone_fn".to_string()),
        "{symbol_names:?}"
    );
    let meta = |key: &str| -> Option<String> {
        conn.query_row(
            "SELECT value FROM index_metadata WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .ok()
    };
    let indexed_at = meta("last_indexed_at").expect("last_indexed_at written");
    let indexed_at = chrono::DateTime::parse_from_rfc3339(&indexed_at)
        .unwrap_or_else(|e| panic!("last_indexed_at {indexed_at:?} is not RFC 3339: {e}"))
        .with_timezone(&chrono::Utc);
    assert!(
        repair_started <= indexed_at && indexed_at <= repair_finished,
        "last_indexed_at {indexed_at} must fall within the repair run [{repair_started}, {repair_finished}]"
    );
    assert!(meta("graph_refresh_required").is_some(), "graph marker set");
    let head = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git rev-parse");
    let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    assert_eq!(meta("head_hash"), Some(head), "head_hash = git HEAD");

    let source_paths = ["src/lib.rs", "src/fresh.rs"];
    let repaired_keys = semantic_keys(&conn, &source_paths);
    let reference_keys = {
        let ref_tmp = tempdir().expect("ref tempdir");
        let ref_db = ref_tmp
            .path()
            .join(".ledgerful")
            .join("state")
            .join("ledger.db");
        fs::create_dir_all(ref_db.parent().expect("ref parent")).expect("ref state");
        let storage =
            ledgerful::state::storage::StorageManager::init(&ref_db).expect("ref storage");
        let root = camino::Utf8PathBuf::from_path_buf(repo.clone()).expect("utf8 repo");
        let mut indexer = ledgerful::index::ProjectIndexer::new(
            storage,
            root,
            ledgerful::config::model::Config::default(),
        );
        indexer.full_index().expect("reference full_index");
        let ref_conn = indexer.storage().get_connection();
        let keys = semantic_keys(ref_conn, &source_paths);
        let parser_version: String = ref_conn
            .query_row(
                "SELECT value FROM index_metadata WHERE key = 'parser_version'",
                [],
                |r| r.get(0),
            )
            .expect("reference parser_version");
        indexer.shutdown_storage().expect("ref shutdown");
        (keys, parser_version)
    };
    let (reference_keys, reference_parser_version) = reference_keys;
    assert_eq!(
        meta("parser_version"),
        Some(reference_parser_version),
        "parser_version equals what a fresh full_index writes"
    );
    assert_eq!(
        repaired_keys, reference_keys,
        "id-free keys match a reference full_index"
    );

    // DoD-4: mixed table — referenced ids and paths survive; no id reused.
    assert_eq!(
        after.history_join, before.history_join,
        "history join unchanged"
    );
    let status = |id: i64| -> String {
        conn.query_row(
            "SELECT parse_status FROM project_files WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("row {id}: {e}"))
    };
    assert_eq!(file_id(&conn, "src/lib.rs"), lib_id, "lib keeps id");
    assert_eq!(status(lib_id), "OK", "lib refreshed");
    assert_eq!(status(gone_id), "DELETED", "gone.rs tombstoned");
    let orphan_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE id = ?1 OR file_path = 'src/orphan.rs'",
            [orphan_id],
            |r| r.get(0),
        )
        .expect("orphan rows");
    assert_eq!(
        orphan_rows, 0,
        "unreferenced removed file is deleted, not tombstoned"
    );
    assert_eq!(
        table_rows(&conn, "project_files", &format!("WHERE id = {ci_id}")),
        ci_row_before,
        "enrichment-only CI row byte-identical"
    );
    let fresh_id = file_id(&conn, "src/fresh.rs");
    assert!(
        !before.file_ids.iter().any(|(id, _)| *id == fresh_id),
        "new id {fresh_id} must not reuse any pre-repair id {:?}",
        before.file_ids
    );

    drop(conn);
    // Signatures and chain still verify.
    let (vout, verr, vcode) = fx.cli(&["verify", "--signatures", "--chain"]);
    assert_eq!(
        vcode, 0,
        "verify after repair; stdout={vout}; stderr={verr}"
    );

    // Round 4: the graph restore the repair prescribes works with CI history
    // present, clears the marker and leaves the CI links unchanged.
    let (gout, gerr, gcode) = fx.cli(GRAPH_RESTORE_ARGS);
    assert_eq!(
        gcode, 0,
        "graph restore after repair; stdout={gout}; stderr={gerr}"
    );
    let conn = rusqlite::Connection::open(fx.db()).expect("reopen ledger.db");
    let marker: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM index_metadata WHERE key = 'graph_refresh_required'",
            [],
            |r| r.get(0),
        )
        .expect("marker");
    assert_eq!(marker, 0, "graph restore clears the repair marker");
    assert_eq!(
        history_join(&conn),
        before.history_join,
        "CI links unchanged by the graph restore"
    );
}

/// The graph restore command the repair notice prescribes (round 4).
const GRAPH_RESTORE_ARGS: &[&str] = &["index", "--incremental", "--analyze-graph"];

// ---------------------------------------------------------------------------
// 0613 DoD-6: no write before the backup, none in a preview, plain refusals
// ---------------------------------------------------------------------------

/// The only `-shm` bytes a reader may legitimately move. The WAL-index header
/// (bundled SQLite, `sqlite3.c` `WalCkptInfo`) is two 48-byte `WalIndexHdr`
/// copies (0..96), then `nBackfill` (96..100), `aReadMark[5]` (100..120) and
/// `aLock[8]` (120..128). `aReadMark[0]` is always 0 and `aLock` is reserved
/// space for the locks, so only `aReadMark[1..=4]` (104..120) can move when a
/// reader opens beside a live connection; that records no stored data. Every
/// other byte must stay identical.
const SHM_MOVABLE_READ_MARKS: std::ops::Range<usize> = 104..120;

/// Recursive map of every path under `dir` to its content hash (`<dir>` for
/// directories). Absent `dir` → empty map. A file that cannot be read is a
/// panic naming it, never the hash of an empty file.
fn tree_hashes(dir: &Path) -> std::collections::BTreeMap<String, String> {
    tree_hashes_with(dir, &|path| fs::read(path))
}

/// [`tree_hashes`] with an injectable file reader (test seam).
fn tree_hashes_with(
    dir: &Path,
    read: &dyn Fn(&Path) -> std::io::Result<Vec<u8>>,
) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    fn walk(
        base: &Path,
        dir: &Path,
        read: &dyn Fn(&Path) -> std::io::Result<Vec<u8>>,
        out: &mut std::collections::BTreeMap<String, String>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("under base")
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.insert(rel, "<dir>".to_string());
                walk(base, &path, read, out);
            } else if rel.ends_with("-shm") {
                let mut bytes =
                    read(&path).unwrap_or_else(|e| panic!("tree_hashes: cannot read {rel}: {e}"));
                if bytes.len() >= SHM_MOVABLE_READ_MARKS.end {
                    bytes[SHM_MOVABLE_READ_MARKS].fill(0);
                }
                out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
            } else {
                let bytes =
                    read(&path).unwrap_or_else(|e| panic!("tree_hashes: cannot read {rel}: {e}"));
                out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
            }
        }
    }
    walk(dir, dir, read, &mut out);
    out
}

/// 0624 item 2a (RED on base): only `aReadMark[1..=4]` (bytes 104..120) of a
/// `-shm` file are ignored. Offsets are literal so this stays an independent
/// oracle of the helper's constant.
#[test]
fn tree_hashes_shm_mask_covers_only_read_mark_slots_one_to_four() {
    let tmp = tempdir().expect("tempdir");
    let shm = tmp.path().join("x-shm");
    let pattern: Vec<u8> = (0..32768_u32).map(|i| (i % 251) as u8).collect();
    fs::write(&shm, &pattern).expect("write shm");
    let base = tree_hashes(tmp.path());
    let flipped = |bytes: &[u8], offset: usize| {
        let mut bytes = bytes.to_vec();
        bytes[offset] ^= 0xFF;
        fs::write(&shm, &bytes).expect("write flipped shm");
        tree_hashes(tmp.path())
    };
    let mut wrong = Vec::new();
    for offset in [104, 112, 119] {
        if flipped(&pattern, offset) != base {
            wrong.push(format!("byte {offset} must be ignored"));
        }
    }
    for offset in [0, 96, 100, 103, 120, 127, 128] {
        if flipped(&pattern, offset) == base {
            wrong.push(format!("byte {offset} must be compared"));
        }
    }
    let short = &pattern[..119];
    fs::write(&shm, short).expect("write short shm");
    let short_base = tree_hashes(tmp.path());
    if flipped(short, 104) == short_base {
        wrong.push("a 119-byte -shm must be hashed unmasked".to_owned());
    }
    assert!(wrong.is_empty(), "{}", wrong.join("; "));
}

/// A tempdir with one ordinary file and one `-shm` file, for the reader tests.
fn reader_fixture() -> tempfile::TempDir {
    let tmp = tempdir().expect("tempdir");
    fs::write(tmp.path().join("plain.txt"), b"plain").expect("plain");
    fs::write(tmp.path().join("x-shm"), [7_u8; 200]).expect("shm");
    tmp
}

/// A reader that fails for the file named `name` only.
fn failing_for(name: &'static str) -> impl Fn(&Path) -> std::io::Result<Vec<u8>> {
    move |path: &Path| {
        if path.file_name().is_some_and(|n| n == name) {
            Err(std::io::Error::other("injected"))
        } else {
            fs::read(path)
        }
    }
}

/// 0624 item 2b (RED on base): a failed ordinary-file read is a panic naming
/// the file, never the hash of an empty file.
#[test]
#[should_panic(expected = "tree_hashes: cannot read plain.txt: injected")]
fn tree_hashes_fails_on_an_ordinary_file_read_error() {
    let tmp = reader_fixture();
    tree_hashes_with(tmp.path(), &failing_for("plain.txt"));
}

/// 0624 item 2b (RED on base): the same for a `-shm` file.
#[test]
#[should_panic(expected = "tree_hashes: cannot read x-shm: injected")]
fn tree_hashes_fails_on_a_shm_read_error() {
    let tmp = reader_fixture();
    tree_hashes_with(tmp.path(), &failing_for("x-shm"));
}

/// Control for the reader tests: the default reader hashes both files.
#[test]
fn tree_hashes_with_the_default_reader_hashes_every_file() {
    let tmp = reader_fixture();
    let map = tree_hashes(tmp.path());
    assert_eq!(
        map.keys().map(String::as_str).collect::<Vec<_>>(),
        ["plain.txt", "x-shm"]
    );
}

/// An indexed repo (no `init`) in `<tmp>/repo`, synthetic home in `<tmp>/home`.
fn indexed_fixture() -> LedgerFixture {
    let fx = LedgerFixture {
        tmp: tempdir().expect("tempdir"),
    };
    let repo = fx.repo();
    fs::create_dir_all(repo.join("src")).expect("src");
    fs::create_dir_all(fx.home()).expect("home");
    fs::write(repo.join("src").join("lib.rs"), LIB_RS_BEFORE).expect("lib.rs");
    git_in(&repo, &["init", "-q"]);
    git_in(&repo, &["config", "user.email", "fixture@example.test"]);
    git_in(&repo, &["config", "user.name", "Fixture"]);
    git_in(&repo, &["add", "-A"]);
    git_in(&repo, &["commit", "-qm", "base", "--no-verify"]);
    ledgerful::state::layout::Layout::new(camino::Utf8Path::from_path(&repo).expect("utf8 repo"))
        .ensure_state_dir()
        .expect("state dir");
    fx.cli_ok(&["index", "--incremental"]);
    fx
}

fn telemetry_counts(db: &Path) -> (i64, i64) {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open read-only");
    let timings: i64 = conn
        .query_row("SELECT COUNT(*) FROM command_timings", [], |r| r.get(0))
        .expect("timings");
    let usage: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM usage_counters",
            [],
            |r| r.get(0),
        )
        .expect("usage");
    (timings, usage)
}

/// A read-only connection that has executed a read, held across the run so the
/// CLI's own read-only open is never the last connection.
fn primed_reader(db: &Path) -> rusqlite::Connection {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("primed reader");
    let _: i64 = conn
        .query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))
        .expect("primed read");
    conn
}

#[rstest::rstest]
#[case::human(&["index", "--repair-metadata", "--dry-run"])]
#[case::json(&["index", "--repair-metadata", "--dry-run", "--json"])]
fn index_repair_preview__primed_reader__no_filesystem_or_telemetry_writes(#[case] args: &[&str]) {
    let fx = indexed_fixture();
    let ledgerful_dir = fx.repo().join(".ledgerful");
    let reader = primed_reader(&fx.db());
    let tree_before = tree_hashes(&ledgerful_dir);
    let counts_before = telemetry_counts(&fx.db());

    let (stdout, stderr, code) = fx.cli(args);
    assert_eq!(code, 0, "preview exits 0; stdout={stdout}; stderr={stderr}");

    let tree_after = tree_hashes(&ledgerful_dir);
    assert_eq!(
        tree_before, tree_after,
        "preview must leave ledger.db, -wal, -shm, ledger.cozo and the state listing unchanged"
    );
    assert_eq!(
        telemetry_counts(&fx.db()),
        counts_before,
        "preview must not add command_timings or usage_counters"
    );
    drop(reader);
}

#[test]
fn index_repair_metadata__executed__adds_no_command_timings_row() {
    let fx = indexed_fixture();
    let (timings_before, usage_before) = telemetry_counts(&fx.db());
    assert!(
        timings_before > 0,
        "the baseline `index` run was self-timed, so timing is on in this fixture"
    );
    fx.cli_ok(&["index", "--repair-metadata", "--yes"]);
    let (timings_after, usage_after) = telemetry_counts(&fx.db());
    assert_eq!(timings_after, timings_before, "repair is not self-timed");
    assert_eq!(usage_after, usage_before, "repair is not usage-counted");
}

#[test]
fn index_repair_metadata__executed_json__prints_nothing_on_stdout() {
    let fx = indexed_fixture();
    let (stdout, stderr, code) = fx.cli(&["index", "--repair-metadata", "--yes", "--json"]);
    assert_eq!(code, 0, "stdout={stdout}; stderr={stderr}");
    assert!(
        stdout.is_empty(),
        "executed --json stays silent: {stdout:?}"
    );
}

#[rstest::rstest]
#[case::no_state(false, &["index", "--repair-metadata", "--yes"])]
#[case::no_state_json_preview(false, &["index", "--repair-metadata", "--dry-run", "--json"])]
#[case::legacy_state(true, &["index", "--repair-metadata", "--yes"])]
#[case::legacy_state_json_preview(true, &["index", "--repair-metadata", "--dry-run", "--json"])]
fn index_repair_metadata__missing_db__refuses_and_creates_nothing(
    #[case] legacy: bool,
    #[case] args: &[&str],
) {
    let fx = LedgerFixture {
        tmp: tempdir().expect("tempdir"),
    };
    let repo = fx.repo();
    fs::create_dir_all(repo.join("src")).expect("src");
    fs::create_dir_all(fx.home()).expect("home");
    fs::write(repo.join("src").join("lib.rs"), LIB_RS_BEFORE).expect("lib.rs");
    git_in(&repo, &["init", "-q"]);
    if legacy {
        let legacy_dir = repo.join(concat!(".change", "guard"));
        fs::create_dir_all(&legacy_dir).expect("legacy dir");
        fs::write(legacy_dir.join("config.toml"), "[index]\n").expect("legacy config");
    }
    let before = tree_hashes(&repo);

    let (stdout, stderr, code) = fx.cli(args);
    assert_ne!(
        code, 0,
        "missing DB must refuse; stdout={stdout}; stderr={stderr}"
    );
    assert!(
        stderr.contains("nothing to repair")
            && stderr.contains("Run `ledgerful index` to create the index."),
        "refusal text: {stderr}"
    );
    assert!(
        !stdout.contains('{'),
        "no JSON on stdout for a refusal: {stdout}"
    );
    assert_eq!(tree_hashes(&repo), before, "nothing created or migrated");
}

#[rstest::rstest]
fn index_repair_metadata__schema_mismatch__refuses_without_writes(
    #[values(
        (-1, "is older than this binary", "Run `ledgerful update --migrate`, then retry."),
        (1, "is newer than this binary", "upgrade ledgerful.")
    )]
    mismatch: (i64, &str, &str),
    #[values(
        &["index", "--repair-metadata", "--yes"][..],
        &["index", "--repair-metadata", "--dry-run", "--json"][..]
    )]
    args: &[&str],
) {
    let (offset, text, action) = mismatch;
    let current = ledgerful::state::migrations::get_migrations_count() as i64;
    let version = current + offset;
    let fx = indexed_fixture();
    {
        let conn = rusqlite::Connection::open(fx.db()).expect("open");
        conn.pragma_update(None, "user_version", version)
            .expect("set user_version");
    }
    let ledgerful_dir = fx.repo().join(".ledgerful");
    let reader = primed_reader(&fx.db());
    let before = tree_hashes(&ledgerful_dir);
    let (stdout, stderr, code) = fx.cli(args);
    assert_ne!(
        code, 0,
        "{args:?} must refuse; stdout={stdout}; stderr={stderr}"
    );
    assert!(
        stderr.contains(&format!("Database schema v{version} ")),
        "names the found version: {stderr}"
    );
    assert!(stderr.contains(text) && stderr.contains(action), "{stderr}");
    assert!(
        !stderr.contains("Schema mismatch detected"),
        "no prompt: {stderr}"
    );
    assert!(!stdout.contains('{'), "no JSON on stdout: {stdout}");
    assert_eq!(tree_hashes(&ledgerful_dir), before, "nothing written");
    drop(reader);
}

/// Round 2 P1: a cold WAL-mode database (no -wal/-shm, no other connection):
/// the preview and the schema refusal create no file and change no byte.
#[rstest::rstest]
fn index_repair_metadata__cold_wal_db__preview_and_refusal_write_nothing(
    #[values(None, Some(62_i64))] version: Option<i64>,
    #[values(
        &["index", "--repair-metadata", "--dry-run"][..],
        &["index", "--repair-metadata", "--dry-run", "--json"][..]
    )]
    args: &[&str],
) {
    let fx = indexed_fixture();
    if let Some(v) = version {
        let conn = rusqlite::Connection::open(fx.db()).expect("open");
        conn.pragma_update(None, "user_version", v)
            .expect("set user_version");
    }
    let journal: String = rusqlite::Connection::open(fx.db())
        .expect("open")
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .expect("journal mode");
    assert_eq!(journal.to_ascii_lowercase(), "wal", "fixture is WAL mode");
    let state = fx.state();
    assert!(
        !state.join("ledger.db-wal").exists() && !state.join("ledger.db-shm").exists(),
        "fixture must be cold (no companions)"
    );
    let before = tree_hashes(&fx.repo().join(".ledgerful"));
    let (stdout, stderr, code) = fx.cli(args);
    if version.is_some() {
        assert_ne!(code, 0, "schema mismatch refuses; stderr={stderr}");
    } else {
        assert_eq!(
            code, 0,
            "preview succeeds; stdout={stdout}; stderr={stderr}"
        );
    }
    assert_eq!(
        tree_hashes(&fx.repo().join(".ledgerful")),
        before,
        "no file created or changed (no -wal/-shm companions)"
    );
}
