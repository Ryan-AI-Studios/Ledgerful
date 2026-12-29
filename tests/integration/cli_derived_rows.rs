//! 0724: environment references, data models, observability patterns and API
//! routes are the same after any index path as after a fresh `ledgerful index`, or a mark says
//! that they can be missing.

use crate::common::{
    git_add_and_commit, git_add_and_commit_if_dirty, isolate_cli_env, run_cli_isolated,
    setup_git_repo, synthetic_home,
};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;

const COMMAND: &str = "ledgerful index --incremental";
const TABLES: [&str; 4] = [
    "env_references",
    "data_models",
    "observability_patterns",
    "api_routes",
];

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const APP: &str = "pub fn run() {\n    helper();\n}\n\nfn helper() {}\n";
const ROUTES: &str = "use axum::Router;\nuse axum::routing::get;\n\n\
                      pub fn app() -> Router {\n    Router::new().route(\"/users\", get(get_users))\n}\n";
const HANDLERS: &str = "pub async fn get_users() {}\n";

fn source(step: u32) -> String {
    format!(
        "#[derive(sqlx::FromRow)]\npub struct Account{step} {{\n    pub id: i64,\n}}\n\n\
         pub fn load() {{\n    let _ = std::env::var(\"APP_TOKEN_{step}\");\n    \
         tracing::error!(\"loaded {step}\");\n}}\n"
    )
}

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn json(root: &Path, args: &[&str]) -> Value {
    let stdout = ledgerful(root, args);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {stdout}"))
}

fn database(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db")).unwrap()
}

fn marked(root: &Path, table: &str) -> bool {
    database(root)
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM index_metadata WHERE key = ?1)",
            [format!("derived_rows_missing:{table}")],
            |row| row.get(0),
        )
        .unwrap()
}

/// Every column of one table except ids and times, sorted.
fn rows(root: &Path, table: &str) -> Vec<String> {
    let (columns, file_id) = match table {
        "env_references" => ("t.var_name, t.reference_kind, t.confidence", "t.file_id"),
        "data_models" => (
            "t.model_name, t.language, t.model_kind, t.confidence, t.evidence",
            "t.model_file_id",
        ),
        "api_routes" => (
            "t.method, t.path_pattern, t.handler_symbol_name, t.framework, t.route_source, \
             t.mount_prefix, t.is_dynamic, t.route_confidence, t.evidence, t.auth_requirements, \
             t.schema_refs, t.owning_service, t.consumers, \
             (SELECT hf.file_path || ':' || s.qualified_name || ':' || s.line_start \
              FROM project_symbols s JOIN project_files hf ON hf.id = s.file_id \
              WHERE s.id = t.handler_symbol_id)",
            "t.handler_file_id",
        ),
        _ => (
            "t.line_start, t.pattern_kind, t.level, t.framework, t.confidence, t.evidence, t.in_test",
            "t.file_id",
        ),
    };
    let conn = database(root);
    let mut statement = conn
        .prepare(&format!(
            "SELECT f.file_path, {columns} FROM {table} t \
             JOIN project_files f ON f.id = {file_id}"
        ))
        .unwrap();
    let width = statement.column_count();
    let mut found: Vec<String> = statement
        .query_map([], |row| {
            (0..width)
                .map(|i| row.get::<_, rusqlite::types::Value>(i))
                .collect::<Result<Vec<_>, _>>()
                .map(|values| format!("{values:?}"))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    found.sort();
    found
}

/// An indexed project with a post-commit hook that runs the binary under test.
fn repo_with_commit_hook() -> tempfile::TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", "mod app;\nmod handlers;\nmod routes;\n");
    write(root, "src/app.rs", APP);
    write(root, "src/routes.rs", ROUTES);
    write(root, "src/handlers.rs", HANDLERS);
    write(root, "src/account.rs", &source(0));
    write(root, "src/gone.rs", &source(7));
    write(root, "src/moved.rs", &source(8));
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    let hooks = root.join(".git").join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    for hook in ["pre-commit", "pre-push", "commit-msg", "post-commit"] {
        let _ = fs::remove_file(hooks.join(hook));
    }
    git_add_and_commit_if_dirty(root, "ledgerful init");

    let exe = env!("CARGO_BIN_EXE_ledgerful").replace('\\', "/");
    let hook = hooks.join("post-commit");
    fs::write(
        &hook,
        format!("#!/bin/sh\nexec \"{exe}\" internal hook-post-commit\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let status = Command::new("git")
        .args(["config", "core.hooksPath", ".git/hooks"])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success());
    tmp
}

fn commit_with_hook(root: &Path, message: &str) {
    for args in [vec!["add", "-A"], vec!["commit", "-m", message]] {
        let mut git = Command::new("git");
        git.args(&args).current_dir(root);
        isolate_cli_env(&mut git, &synthetic_home(root));
        assert!(git.status().unwrap().success(), "git {args:?}");
    }
}

/// The tables are unmarked now and a fresh index finds the same rows.
fn assert_same_as_fresh_index(root: &Path, case: &str) {
    for table in TABLES {
        assert!(!marked(root, table), "{case}: {table} is marked");
    }
    let before: Vec<_> = TABLES.iter().map(|t| rows(root, t)).collect();
    ledgerful(root, &["index"]);
    for (table, before) in TABLES.iter().zip(before) {
        assert!(!before.is_empty(), "{case}: {table} is empty");
        assert_eq!(before, rows(root, table), "{case}: {table}");
    }
}

/// The edits of one commit: edit, new file, deleted file, rename, UTF-16.
fn change_files(root: &Path) {
    write(root, "src/account.rs", &source(1));
    write(root, "src/new.rs", &source(2));
    fs::remove_file(root.join("src/gone.rs")).unwrap();
    fs::rename(root.join("src/moved.rs"), root.join("src/renamed.rs")).unwrap();
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(source(3).encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    fs::write(root.join("src/wide.rs"), utf16).unwrap();
}

#[test]
#[allow(non_snake_case)]
fn rows_after_a_commit_hook_equal_a_fresh_index__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    change_files(root);
    commit_with_hook(root, "change files");
    assert_same_as_fresh_index(root, "hook");
}

#[test]
#[allow(non_snake_case)]
fn rows_after_search_auto_index_equal_a_fresh_index__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    change_files(root);
    ledgerful(root, &["search", "Account", "--auto-index", "--json"]);
    assert_same_as_fresh_index(root, "search --auto-index");
}

#[test]
#[allow(non_snake_case)]
fn rows_after_the_quick_check_repair_equal_a_fresh_index__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    write(root, "src/app/tests.rs", "#[test]\nfn checks_run() {}\n");
    commit_with_hook(root, "add a test");
    ledgerful(root, &["index", "--incremental"]);
    // The hook marks the links to tests, so the quick check indexes the edit.
    // Links that took too long to build stay missing after the hook (0836).
    database(root)
        .execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) \
             VALUES ('test_links_build_ms', '600000')",
            [],
        )
        .unwrap();
    write(root, "src/app.rs", &format!("{APP}// one\n"));
    commit_with_hook(root, "edit app");
    change_files(root);
    // The exit code is not asked: after the repair the plan can still refuse,
    // because no test is linked to the changed files.
    let (stdout, stderr, code) =
        run_cli_isolated(root, &["verify", "--scope", "fast", "--dry-run", "--json"]);
    assert!(
        rows(root, "data_models")
            .iter()
            .any(|row| row.contains("Account1")),
        "the quick check did not index the edit: {code} {stdout} {stderr}"
    );
    assert_same_as_fresh_index(root, "quick check");
}

#[test]
#[allow(non_snake_case)]
fn a_commit_above_the_file_limit_is_repaired_by_an_incremental_index__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    for step in 100..=200 {
        write(root, &format!("src/many/m{step}.rs"), &source(step));
    }
    commit_with_hook(root, "add 101 files");
    for table in TABLES {
        assert!(marked(root, table), "{table}");
    }
    // The hook indexed every file, so the next run has no changed file.
    let indexed: i64 = database(root)
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE file_path LIKE 'src/many/%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 101);
    ledgerful(root, &["index", "--incremental"]);
    assert_same_as_fresh_index(root, "above the file limit");
}

#[test]
#[allow(non_snake_case)]
fn a_new_generated_directory_and_a_broken_file_are_equal_or_marked__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    write(root, "src/__generated__/model.rs", &source(4));
    write(root, "src/broken.rs", "pub fn broken( {\n");
    commit_with_hook(root, "add files");
    let before: Vec<_> = TABLES
        .iter()
        .map(|t| (marked(root, t), rows(root, t)))
        .collect();
    assert!(!before[0].0, "environment references need the text only");
    ledgerful(root, &["index"]);
    for (table, (was_marked, before)) in TABLES.iter().zip(before) {
        assert!(was_marked || before == rows(root, table), "{table}");
    }
}

/// The file and name of the handler of the one route that has `path`.
fn handler_of(root: &Path, path: &str) -> Option<String> {
    database(root)
        .query_row(
            "SELECT (SELECT f.file_path || ':' || s.symbol_name FROM project_symbols s \
              JOIN project_files f ON f.id = s.file_id WHERE s.id = r.handler_symbol_id) \
             FROM api_routes r WHERE r.path_pattern = ?1",
            [path],
            |row| row.get(0),
        )
        .unwrap()
}

/// The route file does not change until the last step; its handler does.
#[test]
#[allow(non_snake_case)]
fn routes_after_a_commit_follow_their_handlers__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    let users = |file: &str| Some(format!("src/{file}:get_users"));
    assert_eq!(handler_of(root, "/users"), users("handlers.rs"));
    change_files(root);
    commit_with_hook(root, "change other files");

    write(
        root,
        "src/handlers.rs",
        &format!("// moved down\n{HANDLERS}"),
    );
    commit_with_hook(root, "edit the handler file");
    assert_eq!(handler_of(root, "/users"), users("handlers.rs"));
    assert_same_as_fresh_index(root, "handler in another file");

    write(root, "src/extra.rs", HANDLERS);
    commit_with_hook(root, "a second handler of the same name");
    assert_eq!(handler_of(root, "/users"), users("extra.rs"));
    assert_same_as_fresh_index(root, "two handlers of one name");

    fs::remove_file(root.join("src/extra.rs")).unwrap();
    commit_with_hook(root, "delete the first handler");
    assert_eq!(handler_of(root, "/users"), users("handlers.rs"));
    assert_same_as_fresh_index(root, "deleted handler file");

    write(root, "src/handlers.rs", "pub async fn list_users() {}\n");
    commit_with_hook(root, "rename the handler");
    assert_eq!(handler_of(root, "/users"), None);
    assert_same_as_fresh_index(root, "renamed handler");

    let routes = ROUTES.replace("get(get_users)", "get(list_users)");
    write(root, "src/routes.rs", &routes);
    commit_with_hook(root, "edit the route file");
    assert_eq!(
        handler_of(root, "/users"),
        Some("src/handlers.rs:list_users".to_string())
    );
    assert_same_as_fresh_index(root, "edited route file");
}

#[test]
#[allow(non_snake_case)]
fn risk_after_a_commit_includes_the_data_model__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    write(root, "src/account.rs", &source(1));
    commit_with_hook(root, "edit the model");
    let risk_of_an_edit = || {
        write(root, "src/account.rs", &source(2));
        // Without the overall limit: a slow machine would stop before some reasons.
        let packet = json(root, &["change-context", "--json", "--timeout", "0"]);
        (packet["riskLevel"].clone(), packet["riskReasons"].clone())
    };
    let after_hook = risk_of_an_edit();
    assert!(
        after_hook.1.to_string().contains("Data model changed"),
        "{after_hook:?}"
    );
    // The same state for the fresh index: the committed tree, then the edit.
    write(root, "src/account.rs", &source(1));
    ledgerful(root, &["index"]);
    assert_eq!(after_hook, risk_of_an_edit());
}

/// What each reader says while rows can be missing.
fn assert_reports_missing_rows(root: &Path) {
    for args in [
        &["endpoints", "--json"][..],
        &["data-models", "list", "--json"],
        &["data-models", "impact", "--changed", "--json"],
        &["security", "impact", "--changed", "--json"],
        &["security", "boundaries", "--json"],
        &["services", "diff", "--json"],
        &["configure", "--json"],
    ] {
        let out = json(root, args);
        assert!(
            out["indexNote"].to_string().contains(COMMAND),
            "{args:?}: {out}"
        );
        assert_ne!(out["emptyReason"], "cleanDiff", "{args:?}: {out}");
    }
    let diff = ledgerful(root, &["config", "diff"]);
    assert!(diff.contains(COMMAND), "{diff}");

    let packet = json(root, &["change-context", "--json"]);
    assert!(
        packet["analysisWarnings"].to_string().contains(COMMAND),
        "{packet}"
    );
    assert_eq!(packet["affectedFlows"]["status"], "incomplete", "{packet}");
    assert!(
        packet["nextActions"].to_string().contains(COMMAND),
        "{packet}"
    );

    let check = json(root, &["index", "--check", "--json"]);
    assert!(
        check["surfaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "derived" && row["status"] == "stale"),
        "{check}"
    );
    let (_, stderr, code) = run_cli_isolated(root, &["index", "--check", "--strict"]);
    assert_ne!(code, 0, "{stderr}");
}

#[test]
#[allow(non_snake_case)]
fn readers_say_that_rows_can_be_missing__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    for table in TABLES {
        database(root)
            .execute(
                "INSERT OR REPLACE INTO index_metadata (key, value) VALUES (?1, '1')",
                [format!("derived_rows_missing:{table}")],
            )
            .unwrap();
    }
    // A clean tree: "nothing changed" is not known while routes can be missing.
    let changed = json(root, &["endpoints", "--changed", "--json"]);
    assert_eq!(changed["emptyReason"], "staleIndex", "{changed}");
    // A changed handler, so that change-context has flows to judge.
    write(root, "src/handlers.rs", &format!("{HANDLERS}// edited\n"));
    assert_reports_missing_rows(root);
}

#[test]
#[allow(non_snake_case)]
fn ask_says_that_routes_can_be_missing__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    let conn = database(root);
    conn.execute("DELETE FROM api_routes", []).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('derived_rows_missing:api_routes', '1')",
        [],
    )
    .unwrap();
    drop(conn);
    // No model is configured, so only the lines before the fallback are asked.
    let (stdout, stderr, _) = run_cli_isolated(root, &["ask", "--timeout", "1", "list routes"]);
    assert!(
        stderr.contains("The index may lack rows: API routes"),
        "stdout={stdout} stderr={stderr}"
    );
}

/// An index of an older release has no tracked keys and can have holes.
#[test]
#[allow(non_snake_case)]
fn an_older_index_is_reported_until_it_is_indexed_again__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    database(root)
        .execute(
            "DELETE FROM index_metadata WHERE key LIKE 'derived_rows_%'",
            [],
        )
        .unwrap();
    let list = json(root, &["data-models", "list", "--json"]);
    assert!(list["indexNote"].to_string().contains(COMMAND), "{list}");

    ledgerful(root, &["index", "--incremental"]);
    let list = json(root, &["data-models", "list", "--json"]);
    assert!(list.get("indexNote").is_none(), "{list}");
}

#[test]
#[allow(non_snake_case)]
fn repair_metadata_leaves_the_tables_marked__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    database(root)
        .execute(
            "DELETE FROM index_metadata WHERE key = 'last_indexed_at'",
            [],
        )
        .unwrap();
    ledgerful(root, &["index", "--repair-metadata", "--yes"]);
    for table in TABLES {
        assert!(marked(root, table), "{table}");
    }
}
