use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::analysis::dependencies::DependencyImpactProvider;
use crate::impact::enrichment::api::ApiProvider;
use crate::impact::enrichment::data_models::DataModelProvider;
use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider};
use crate::impact::packet::{ChangedFile, ImpactPacket, RiskImpact};
use crate::index::languages;
use crate::index::routes::{RouteExtractor, route_row};
use crate::state::migrations::get_migrations;
use crate::state::storage::StorageManager;
use rusqlite::Connection;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const ROUTES: &str = r#"use axum::Router;
use axum::routing::{get, post};

pub async fn list_users() -> u32 {
    1
}

pub async fn add_user() -> u32 {
    2
}

pub fn app() -> Router {
    Router::new()
        .route("/users", get(list_users))
        .route("/add", post(add_user))
}

pub fn other() -> u32 {
    3
}
"#;

const MODELS: &str = r#"#[derive(sqlx::FromRow)]
pub struct Account {
    pub id: i64,
}

#[derive(sqlx::FromRow)]
pub struct Team {
    pub id: i64,
}

impl Account {
    pub fn key(&self) -> i64 {
        self.id
    }
}

pub fn other() -> u32 {
    3
}
"#;

struct Run {
    impact: RiskImpact,
    packet: ImpactPacket,
}

impl Run {
    fn reasons(&self) -> Vec<String> {
        let mut reasons = self.impact.texts();
        reasons.sort();
        reasons
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Commit `base`, write `now` (`None` deletes the file) and score the listed
/// files of `now` against an index that holds their routes and models.
fn run(base: &[(&str, &str)], now: &[(&str, Option<&str>)], generated: Option<&str>) -> Run {
    run_with(base, now, generated, None)
}

/// As [`run`], with `status` for every file instead of the one Git would give.
fn run_listed(base: &[(&str, &str)], now: &[(&str, &str)], status: &str) -> Run {
    let now: Vec<(&str, Option<&str>)> = now.iter().map(|(p, c)| (*p, Some(*c))).collect();
    run_with(base, &now, None, Some(status))
}

fn run_with(
    base: &[(&str, &str)],
    now: &[(&str, Option<&str>)],
    generated: Option<&str>,
    forced: Option<&str>,
) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "core.autocrlf", "false"]);
    write(root, "README.md", "base\n");
    for (path, content) in base {
        write(root, path, content);
    }
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "base", "--no-gpg-sign"]);

    let mut conn = Connection::open_in_memory().unwrap();
    get_migrations().to_latest(&mut conn).unwrap();
    if let Some(dir_path) = generated {
        conn.execute(
            "INSERT INTO project_topology (dir_path, role, last_indexed_at)
             VALUES (?1, 'GENERATED', '2026-01-01T00:00:00Z')",
            [dir_path],
        )
        .unwrap();
    }
    let mut file_id_map = HashMap::new();
    let mut changes = Vec::new();
    for (path, content) in now {
        let previous = base.iter().find(|(p, _)| p == path).map(|(_, c)| *c);
        let status = match (previous, content) {
            (_, None) => "Deleted",
            (None, Some(_)) => "Added",
            (Some(_), Some(_)) => "Modified",
        };
        match content {
            Some(content) => write(root, path, content),
            None => fs::remove_file(root.join(path)).unwrap(),
        }
        // A deleted file keeps the rows of its last version.
        let indexed = content.or(previous).unwrap_or_default();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, 'Rust', 'hash', 1, '2026-01-01T00:00:00Z')",
            [*path],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        file_id_map.insert(PathBuf::from(path), file_id);
        for route in languages::extract_routes(Path::new(path), indexed, &[]).unwrap() {
            let row = route_row(&conn, file_id, &route).unwrap();
            RouteExtractor::insert_route_batch(&conn, &[row]).unwrap();
        }
        for model in languages::extract_data_models(Path::new(path), indexed, &[]).unwrap() {
            crate::index::data_models::insert_model(
                &conn,
                file_id,
                &model,
                false,
                "2026-01-01T00:00:00Z",
            )
            .unwrap();
        }
        changes.push(ChangedFile {
            path: PathBuf::from(path),
            status: forced.unwrap_or(status).to_string(),
            symbols: content.and_then(|c| languages::parse_symbols(Path::new(path), c).unwrap()),
            ..ChangedFile::default()
        });
    }

    let storage = StorageManager::init_from_conn(conn);
    let config = Config::default();
    let context = EnrichmentContext {
        storage: &storage,
        config: &config,
        file_id_map,
        project_root: root.to_path_buf(),
        warnings: Arc::new(Mutex::new(Vec::new())),
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
        skip_git_history_enrichment: false,
        history_budget: None,
        overall_deadline: None,
    };
    let mut packet = ImpactPacket {
        changes,
        ..ImpactPacket::default()
    };
    ApiProvider.enrich(&context, &mut packet).unwrap();
    DataModelProvider.enrich(&context, &mut packet).unwrap();
    let impact = DependencyImpactProvider
        .analyze(&packet, &Default::default(), &config)
        .unwrap();
    Run { impact, packet }
}

fn edit(path: &str, before: &str, after: &str) -> Run {
    assert_ne!(before, after, "the edit changes nothing");
    run(&[(path, before)], &[(path, Some(after))], None)
}

fn replaced(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "{from}");
    text.replace(from, to)
}

#[test]
fn an_untouched_route_is_no_reason() {
    let run = edit("routes.rs", ROUTES, &replaced(ROUTES, "    3\n", "    4\n"));
    assert_eq!(run.reasons(), Vec::<String>::new());
    assert_eq!(run.impact.level(), None);
    // The file still lists what it has.
    assert_eq!(run.packet.changes[0].api_routes.len(), 2);
}

#[test]
fn an_edited_handler_marks_its_route_only() {
    let run = edit("routes.rs", ROUTES, &replaced(ROUTES, "    1\n", "    5\n"));
    assert_eq!(run.reasons(), ["Public API route change: GET /users"]);
    assert_eq!(
        run.impact.level(),
        Some(crate::impact::packet::RiskLevel::Medium)
    );
}

#[test]
fn a_changed_path_or_method_names_the_old_and_the_new_route() {
    let run = edit(
        "routes.rs",
        ROUTES,
        &replaced(ROUTES, "\"/add\", post(", "\"/add\", get("),
    );
    assert_eq!(
        run.reasons(),
        [
            "Public API removal: POST /add",
            "Public API route added: GET /add",
        ]
    );
    assert_eq!(
        run.impact.level(),
        Some(crate::impact::packet::RiskLevel::Medium)
    );

    let run = edit(
        "routes.rs",
        ROUTES,
        &replaced(ROUTES, "\"/add\"", "\"/users/add\""),
    );
    assert_eq!(
        run.reasons(),
        [
            "Public API removal: POST /add",
            "Public API route added: POST /users/add",
        ]
    );
}

#[test]
fn a_removed_route_is_named_as_removed() {
    let run = edit(
        "routes.rs",
        ROUTES,
        &replaced(ROUTES, "\n        .route(\"/add\", post(add_user))", ""),
    );
    assert_eq!(run.reasons(), ["Public API removal: POST /add"]);
    assert_eq!(
        run.impact.level(),
        Some(crate::impact::packet::RiskLevel::Medium)
    );
}

#[test]
fn moved_routes_and_handlers_are_no_change() {
    let moved = replaced(
        &replaced(
            ROUTES,
            "pub async fn list_users() -> u32 {\n    1\n}\n\n",
            "",
        ),
        "pub fn other()",
        "pub async fn list_users() -> u32 {\n    1\n}\n\npub fn other()",
    );
    let moved = replaced(
        &moved,
        ".route(\"/users\", get(list_users))\n        .route(\"/add\", post(add_user))",
        ".route(\"/add\", post(add_user))\n        .route(\"/users\", get(list_users))",
    );
    let run = edit("routes.rs", ROUTES, &moved);
    assert_eq!(run.reasons(), Vec::<String>::new());
}

#[test]
fn equal_routes_count_by_number() {
    let line = ".route(\"/users\", get(list_users))";
    let twice = replaced(ROUTES, line, &format!("{line}\n        {line}"));
    let run = edit("routes.rs", &twice, ROUTES);
    assert_eq!(run.reasons(), ["Public API removal: GET /users"]);
    let run = edit("routes.rs", ROUTES, &twice);
    assert_eq!(run.reasons(), ["Public API route change: GET /users"]);
}

#[test]
fn an_inline_handler_counts_only_when_edited() {
    let before = replaced(ROUTES, "get(list_users)", "get(|| async { \"ok\" })");
    let run = edit(
        "routes.rs",
        &before,
        &replaced(&before, "    3\n", "    4\n"),
    );
    assert_eq!(run.reasons(), Vec::<String>::new());
    let run = edit("routes.rs", &before, &replaced(&before, "\"ok\"", "\"no\""));
    assert_eq!(run.reasons(), ["Public API route change: GET /users"]);
}

/// 0792: routes of a shortened script are not read, which is no removal.
#[test]
fn a_script_that_is_shortened_or_restored_has_no_route_changes() {
    let line = "app.get('/users', getUsers);";
    let long = format!("{line}{}", "f(1);".repeat(3000));
    for (before, after) in [(line, long.as_str()), (long.as_str(), line)] {
        let run = edit("server.js", before, after);
        assert_eq!(run.reasons(), Vec::<String>::new());
    }
    let run = edit("server.js", line, "app.get('/people', getUsers);");
    assert_eq!(
        run.reasons(),
        [
            "Public API removal: GET /users",
            "Public API route added: GET /people",
        ]
    );
}

/// 0876: a route that was not there before reads as added, and stays low.
#[test]
fn an_added_route_is_named_as_added() {
    let line = "app.get('/users', getUsers);";
    let both = format!("{line}\napp.get('/x', getUsers);");
    let run = edit("server.js", line, &both);
    assert_eq!(run.reasons(), ["Public API route added: GET /x"]);
    assert_eq!(
        run.impact.level(),
        Some(crate::impact::packet::RiskLevel::Low)
    );
}

#[test]
fn a_handler_behind_a_middleware_counts() {
    let before = "function auth() {}\nfunction getUsers() {\n  return 1;\n}\nfunction other() {\n  return 2;\n}\napp.get(\"/x\", auth, getUsers);\n";
    let run = edit(
        "server.ts",
        before,
        &replaced(before, "return 2", "return 3"),
    );
    assert_eq!(run.reasons(), Vec::<String>::new());
    let run = edit(
        "server.ts",
        before,
        &replaced(before, "return 1", "return 3"),
    );
    assert_eq!(run.reasons(), ["Public API route change: GET /x"]);
}

#[test]
fn a_handler_in_another_changed_file_counts() {
    let routes = "use crate::handlers::list_users;\n\npub fn app() -> Router {\n    Router::new().route(\"/users\", get(list_users))\n}\n\npub fn other() -> u32 {\n    3\n}\n";
    let handlers =
        "pub async fn list_users() -> u32 {\n    1\n}\n\npub fn unrelated() -> u32 {\n    2\n}\n";
    let edited_routes = replaced(routes, "    3\n", "    4\n");
    let base = [("routes.rs", routes), ("handlers.rs", handlers)];

    for (from, to, expected) in [
        ("    2\n", "    7\n", Vec::new()),
        (
            "    1\n",
            "    7\n",
            vec!["Public API route change: GET /users"],
        ),
    ] {
        let edited_handlers = replaced(handlers, from, to);
        let run = run(
            &base,
            &[
                ("routes.rs", Some(&edited_routes)),
                ("handlers.rs", Some(&edited_handlers)),
            ],
            None,
        );
        assert_eq!(run.reasons(), expected);
    }
}

#[test]
fn every_route_of_a_new_file_is_new() {
    let run = run(&[], &[("routes.rs", Some(ROUTES))], None);
    assert_eq!(
        run.reasons(),
        [
            "Public API route added: GET /users",
            "Public API route added: POST /add",
        ]
    );
}

#[test]
fn a_deleted_file_names_each_removal_once() {
    let run = run(&[("routes.rs", ROUTES)], &[("routes.rs", None)], None);
    assert_eq!(
        run.reasons(),
        [
            "Public API removal: GET /users",
            "Public API removal: POST /add",
        ]
    );
    assert_eq!(run.packet.risk_reasons, Vec::<String>::new());
}

#[test]
fn without_a_readable_previous_version_every_route_counts() {
    let all = [
        "Public API route change: GET /users",
        "Public API route change: POST /add",
    ];
    let broken = format!("{ROUTES}\nfn broken( {{\n");
    let run_broken = edit("routes.rs", ROUTES, &broken);
    assert_eq!(run_broken.reasons(), all);

    let previous_broken = edit("routes.rs", &broken, ROUTES);
    assert_eq!(previous_broken.reasons(), all);

    // Listed as modified, but not in the commit: the previous version is unknown.
    let unknown = run_listed(&[], &[("routes.rs", ROUTES)], "Modified");
    assert_eq!(unknown.reasons(), all);
}

#[test]
fn an_untouched_model_is_no_reason() {
    // Also an edit in an `impl` block, which is not the declaration.
    let run = edit(
        "models.rs",
        MODELS,
        &replaced(MODELS, "        self.id\n", "        self.id + 1\n"),
    );
    assert_eq!(run.reasons(), Vec::<String>::new());
    assert_eq!(run.impact.level(), None);
    assert_eq!(run.packet.changes[0].data_models.len(), 2);
}

#[test]
fn a_changed_field_and_a_removed_model_are_named() {
    let run = edit(
        "models.rs",
        MODELS,
        &replaced(
            MODELS,
            "pub struct Account {\n    pub id: i64,",
            "pub struct Account {\n    pub id: i32,",
        ),
    );
    assert_eq!(run.reasons(), ["Data model changed: Account (SCHEMA)"]);
    assert_eq!(
        run.impact.level(),
        Some(crate::impact::packet::RiskLevel::Medium)
    );

    let run = edit(
        "models.rs",
        MODELS,
        &replaced(
            MODELS,
            "#[derive(sqlx::FromRow)]\npub struct Team {\n    pub id: i64,\n}\n\n",
            "",
        ),
    );
    assert_eq!(run.reasons(), ["Data model removed: Team (SCHEMA)"]);
    assert_eq!(
        run.impact.level(),
        Some(crate::impact::packet::RiskLevel::Medium)
    );
}

#[test]
fn a_model_of_a_generated_directory_keeps_its_weight() {
    let changed = replaced(
        MODELS,
        "pub struct Team {\n    pub id: i64,",
        "pub struct Team {\n    pub id: i32,",
    );
    let run = run(
        &[("gen/models.rs", MODELS)],
        &[("gen/models.rs", Some(&changed))],
        Some("gen"),
    );
    assert_eq!(run.reasons(), ["Data model changed: Team (GENERATED)"]);
    assert_eq!(
        run.impact.level(),
        Some(crate::impact::packet::RiskLevel::Medium)
    );
}

const CHANGED_USERS: [&str; 1] = ["Public API route change: GET /users"];

#[test]
fn a_handler_inside_a_call_counts() {
    let wrapped = replaced(ROUTES, "get(list_users)", "get(with_audit(list_users))");
    let run = edit(
        "routes.rs",
        &wrapped,
        &replaced(&wrapped, "    1\n", "    5\n"),
    );
    assert_eq!(run.reasons(), CHANGED_USERS);

    let chain = replaced(ROUTES, "get(list_users)", "get(list_users).post(add_user)");
    let run = edit("routes.rs", &chain, &replaced(&chain, "    1\n", "    5\n"));
    assert_eq!(run.reasons(), CHANGED_USERS);
}

/// 0786: a file with JSX is compared like any other. The plain grammar could not
/// read it, so every route and model of the file was a reason.
#[test]
fn only_what_changed_is_a_reason_in_a_file_with_jsx() {
    let page = "export function load() { return 1; }\n\
                export function Page() { return <p>it's <b>1</b></p>; }\n\
                export interface User { id: number }\n\
                export interface Team { id: number }\n\
                app.get('/items', load);\n";
    let after = |from: &str, to: &str| {
        edit("src/models/page.tsx", page, &replaced(page, from, to)).reasons()
    };
    assert_eq!(after("<b>1", "<b>2"), Vec::<String>::new());
    assert_eq!(
        after("User { id: number", "User { id: string"),
        ["Data model changed: User (INTERFACE)"]
    );
    assert_eq!(
        after("return 1", "return 2"),
        ["Public API route change: GET /items"]
    );
}

#[test]
fn a_called_middleware_counts_in_typescript() {
    let before = "function requireAuth() {\n  return 1;\n}\nfunction getUsers() {\n  return 2;\n}\napp.get(\"/x\", requireAuth(), getUsers);\n";
    let run = edit(
        "server.ts",
        before,
        &replaced(before, "return 1", "return 7"),
    );
    assert_eq!(run.reasons(), ["Public API route change: GET /x"]);
}

#[test]
fn a_routing_method_is_not_a_changed_function_of_another_file() {
    let other = "pub fn get() -> u32 {\n    1\n}\n";
    let edited_routes = replaced(ROUTES, "    3\n", "    4\n");
    let edited_other = replaced(other, "    1\n", "    2\n");
    let run = run(
        &[("routes.rs", ROUTES), ("cache.rs", other)],
        &[
            ("routes.rs", Some(&edited_routes)),
            ("cache.rs", Some(&edited_other)),
        ],
        None,
    );
    assert_eq!(run.reasons(), Vec::<String>::new());
}

#[test]
fn a_function_named_by_a_python_decorator_or_parameter_counts() {
    let before = r#"from fastapi import APIRouter, Depends

router = APIRouter()


def verify_token():
    return 1


def get_user():
    return 2


def other():
    return 3


@router.get("/items", dependencies=[Depends(verify_token)])
def list_items():
    return []


@router.get("/me")
def me(user=Depends(get_user)):
    return user
"#;
    for (from, expected) in [
        ("return 1", vec!["Public API route change: GET /items"]),
        ("return 2", vec!["Public API route change: GET /me"]),
        ("return 3", Vec::new()),
    ] {
        let run = edit("api.py", before, &replaced(before, from, "return 9"));
        assert_eq!(run.reasons(), expected, "{from}");
    }
}

#[test]
fn a_function_named_by_a_rust_attribute_counts() {
    let before = "fn audit() -> u32 {\n    1\n}\n\n#[get(\"/users\")]\n#[wrap(audit)]\nasync fn list_users() {}\n";
    let run = edit("routes.rs", before, &replaced(before, "    1\n", "    5\n"));
    assert_eq!(run.reasons(), CHANGED_USERS);
}

#[test]
fn a_layer_or_prefix_of_the_router_expression_counts_for_its_routes() {
    let both = [
        "Public API route change: GET /users",
        "Public API route change: POST /add",
    ];
    let last = ".route(\"/add\", post(add_user))";
    let layered = replaced(
        ROUTES,
        last,
        &format!("{last}\n        .layer(from_fn(other))"),
    );
    let run = edit("routes.rs", ROUTES, &layered);
    assert_eq!(run.reasons(), both);
    // The body of a layer on the whole router is not followed.
    let run = edit(
        "routes.rs",
        &layered,
        &replaced(&layered, "    3\n", "    4\n"),
    );
    assert_eq!(run.reasons(), Vec::<String>::new());

    let nested = "pub fn app() -> Router {\n    Router::new().nest(\"/v1\", Router::new().route(\"/users\", get(list_users)))\n}\n";
    let run = edit("routes.rs", nested, &replaced(nested, "/v1", "/v2"));
    assert_eq!(run.reasons(), ["Public API route change: GET /v2/users"]);
}

#[test]
fn an_attribute_of_a_handler_counts_and_a_doc_comment_does_not() {
    let handler = "pub async fn list_users()";
    let traced = replaced(ROUTES, handler, &format!("#[instrument]\n{handler}"));
    assert_eq!(edit("routes.rs", ROUTES, &traced).reasons(), CHANGED_USERS);
    let documented = replaced(ROUTES, handler, &format!("/// Lists.\n{handler}"));
    assert_eq!(
        edit("routes.rs", ROUTES, &documented).reasons(),
        Vec::<String>::new()
    );
}

#[test]
fn what_stands_in_front_of_a_model_is_part_of_it() {
    let team = "#[derive(sqlx::FromRow)]\npub struct Team";
    let renamed = replaced(
        MODELS,
        team,
        "#[derive(sqlx::FromRow)]\n#[serde(rename_all = \"camelCase\")]\npub struct Team",
    );
    let run = edit("models.rs", MODELS, &renamed);
    assert_eq!(run.reasons(), ["Data model changed: Team (SCHEMA)"]);

    let python = "@dataclass(frozen=True)\nclass User:\n    id: int\n";
    let run = edit("models.py", python, &replaced(python, "True", "False"));
    assert_eq!(run.reasons(), ["Data model changed: User (CLASS)"]);

    let typescript = "@Entity(\"users\")\nexport class User {\n  id: number;\n}\n";
    let run = edit(
        "user.ts",
        typescript,
        &replaced(typescript, "\"users\"", "\"accounts\""),
    );
    assert_eq!(run.reasons(), ["Data model changed: User (CLASS)"]);
}
