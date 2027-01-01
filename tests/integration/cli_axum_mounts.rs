//! 0896: the paths that `endpoints` names for an Axum application of several
//! files are those that the compiled application answers, and the rows of an
//! incremental index are those of a fresh one.

use std::fs;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tempfile::{TempDir, tempdir};
use tower::ServiceExt;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

#[allow(dead_code)]
#[path = "../fixtures/axum_app/main.rs"]
mod axum_app;

const MAIN: &str = include_str!("../fixtures/axum_app/main.rs");

const FILES: [(&str, &str); 5] = [
    ("src/main.rs", MAIN),
    (
        "src/handlers.rs",
        include_str!("../fixtures/axum_app/handlers.rs"),
    ),
    (
        "src/health.rs",
        include_str!("../fixtures/axum_app/health.rs"),
    ),
    (
        "src/api/mod.rs",
        include_str!("../fixtures/axum_app/api/mod.rs"),
    ),
    (
        "src/api/admin.rs",
        include_str!("../fixtures/axum_app/api/admin.rs"),
    ),
];

/// Every route of the application.
const ROUTES: [&str; 10] = [
    "DELETE /api/items/{id}",
    "GET /",
    "GET /api/items",
    // Axum serves `/` of a nested router at the prefix itself.
    "GET /api/users",
    "GET /api/users/{id}",
    "GET /healthz",
    "GET /v2/status",
    "POST /api/items",
    "POST /v2/admin/reload",
    "PUT /v2/admin/settings",
];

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

/// An indexed project of the application with this `main.rs`.
fn indexed(main: &str) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(&root, ".git/info/exclude", "home/\n");
    for (path, content) in FILES {
        write(&root, path, content);
    }
    write(&root, "src/main.rs", main);
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

/// `METHOD mountedPath`, or `METHOD path` without one, of each route.
fn routes(root: &Path) -> Vec<String> {
    let stdout = ledgerful(root, &["endpoints", "--json"]);
    let found: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    let mut rows: Vec<String> = found["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let path = row["mountedPath"].as_str().or(row["path"].as_str());
            format!("{} {}", row["method"].as_str().unwrap(), path.unwrap())
        })
        .collect();
    rows.sort_unstable();
    rows
}

/// The stored routes and mounts.
fn stored(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut rows = Vec::new();
    for sql in [
        "SELECT concat_ws(' ', f.file_path, r.method, r.path_pattern, \
         ifnull(r.mount_prefix, '-'), ifnull(r.own_prefix, '-'), ifnull(r.router, '-'), \
         r.is_dynamic) FROM api_routes r JOIN project_files f ON f.id = r.handler_file_id \
         ORDER BY 1",
        "SELECT concat_ws(' ', f.file_path, ifnull(m.parent, '-'), m.module, m.name, \
         ifnull(m.prefix, '?')) FROM route_mounts m JOIN project_files f ON f.id = m.file_id \
         ORDER BY 1",
    ] {
        let mut statement = conn.prepare(sql).unwrap();
        let found = statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap();
        rows.extend(found.map(Result::unwrap));
    }
    rows
}

/// The status of the compiled application for `METHOD path`, with a value for
/// each dynamic part.
fn status(route: &str) -> StatusCode {
    let (method, path) = route.split_once(' ').unwrap();
    let path: Vec<&str> = path
        .split('/')
        .map(|part| if part.starts_with('{') { "7" } else { part })
        .collect();
    let request = Request::builder()
        .method(method)
        .uri(path.join("/"))
        .body(Body::empty())
        .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(axum_app::app().oneshot(request))
        .unwrap()
        .status()
}

#[test]
#[allow(non_snake_case)]
fn endpoints_names_the_paths_that_an_axum_application_answers__slow() {
    let (_tmp, root) = indexed(MAIN);
    let named = routes(&root);
    assert_eq!(named, ROUTES);
    for route in &named {
        let status = status(route);
        assert!(
            status != StatusCode::NOT_FOUND && status != StatusCode::METHOD_NOT_ALLOWED,
            "{route}: {status}"
        );
    }
    // A path with a part like `{id}` is told as dynamic, also below a prefix.
    let rows = stored(&root);
    let with_part: Vec<&String> = rows.iter().filter(|row| row.contains('{')).collect();
    assert_eq!(with_part.len(), 2, "{rows:?}");
    assert!(with_part.iter().all(|row| row.ends_with(" 1")), "{rows:?}");
    // Without its mount a path does not answer.
    assert_eq!(status("GET /items"), StatusCode::NOT_FOUND);
    assert_eq!(status("GET /api/users/"), StatusCode::NOT_FOUND);
}

#[test]
#[allow(non_snake_case)]
fn an_edit_of_the_axum_mounts_alone_gives_the_rows_of_a_fresh_index__slow() {
    let (_tmp, root) = indexed(MAIN);
    let moved: String = MAIN
        .lines()
        .filter(|line| !line.contains("\"/v2\""))
        .map(|line| format!("{}\n", line.replace("\"/api\"", "\"/service\"")))
        .collect();
    assert!(moved.contains("\"/service\"") && !moved.contains("\"/v2\""));

    write(&root, "src/main.rs", &moved);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(
        routes(&root),
        [
            "DELETE /service/items/{id}",
            "GET /",
            "GET /healthz",
            "GET /service/items",
            "GET /service/users",
            "GET /service/users/{id}",
            // No file mounts `api` any more.
            "GET /status",
            "POST /admin/reload",
            "POST /service/items",
            "PUT /admin/settings",
        ]
    );
    let (_other, fresh) = indexed(&moved);
    assert_eq!(stored(&root), stored(&fresh));
}

#[test]
#[allow(non_snake_case)]
fn a_module_file_only_for_tests_gives_no_prefix__slow() {
    let (_tmp, root) = indexed(MAIN);
    let before = routes(&root);
    let harness = "use axum::Router;\n\
         pub fn test_app() -> Router {\n\
         \x20   Router::new().nest(\"/test\", crate::handlers::router())\n\
         }\n";
    write(&root, "src/harness.rs", harness);
    let main = format!("{MAIN}\n#[cfg(test)]\nmod harness;\n");
    write(&root, "src/main.rs", &main);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(routes(&root), before);
    ledgerful(&root, &["index", "--analyze-graph"]);
    assert_eq!(routes(&root), before);

    // The edit of the declaration alone makes it part of the program, which then
    // mounts the router in two ways.
    write(&root, "src/main.rs", &main.replace("#[cfg(test)]\n", ""));
    ledgerful(&root, &["index", "--incremental"]);
    let both = routes(&root);
    assert!(both.contains(&"GET /items".to_string()), "{both:?}");
    write(&root, "src/main.rs", &main);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(routes(&root), before);
}
