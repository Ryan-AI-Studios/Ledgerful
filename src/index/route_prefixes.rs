//! The prefixes that mounts in other files give routes (0889). One file says
//! what it mounts, another holds the routes, so the whole prefix is composed
//! from the stored rows after either writer. It is a function of those rows
//! only, so it does not depend on which file was indexed last. A prefix that is
//! not sure is left out: the route keeps the prefix of its own file.

use crate::index::languages::rust::join_mount_prefix;
use crate::index::languages::typescript::join_prefix;
use crate::index::resolve::{FileBindings, ImportIndex, PathTarget};
use crate::index::test_mapping::is_test_path;
use crate::index::test_modules::is_only_for_tests;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;
use std::collections::HashMap;

/// A longer chain of routers gets no prefix.
const MAX_DEPTH: usize = 32;

/// A router: the file that holds it and the name under which it leaves it.
type Router = (i64, String);

/// How prefixes are joined: as written for Python, else as the reader of the
/// language does within one file.
#[derive(Debug, Clone, Copy)]
enum Join {
    Python,
    Script,
    Rust,
}

struct Mount {
    file_id: i64,
    parent: Option<String>,
    style: Join,
    prefix: Option<String>,
    replaces: bool,
}

/// What the mounts of a router give it. Empty when nothing mounts it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Whole {
    prefix: String,
    replaces: bool,
}

fn join(style: Join, front: &str, prefix: &str) -> String {
    match style {
        Join::Python => format!("{front}{prefix}"),
        Join::Script => join_prefix(front, prefix),
        Join::Rust => join_mount_prefix(front, prefix),
    }
}

/// The one file of the module `module`, a path from `crate`, `self` or `super`
/// as `file_id` writes it, that can hold the function `name`.
fn rust_module(index: &ImportIndex, file_id: i64, module: &str, name: &str) -> Option<i64> {
    let supers = module
        .split("::")
        .take_while(|part| *part == "super")
        .count();
    // A `super` path is read from the module of the file alone. The reader of
    // `use` also tries it from inside an inline module.
    let module = if supers == 0 {
        module.to_string()
    } else {
        let mut own: Vec<&str> = index.own_module(file_id)?.split("::").collect();
        if supers >= own.len() {
            return None;
        }
        own.truncate(own.len() - supers);
        own.extend(module.split("::").skip(supers));
        own.join("::")
    };
    let path = format!("{module}::{name}");
    match index.rust_path(file_id, &path, &FileBindings::new()) {
        PathTarget::Files { files, .. } => match files.as_slice() {
            [one] => Some(*one),
            _ => None,
        },
        _ => None,
    }
}

/// The whole prefix that the mounts give `router`, and the number of routers
/// above it. `None` when it cannot be told: an unknown prefix, two different
/// ones, a circle or a chain that is too long. `above` holds the routers that
/// are being read below this one.
fn outer(
    mounts: &HashMap<Router, Vec<Mount>>,
    router: &Router,
    known: &mut HashMap<Router, (Whole, usize)>,
    above: &mut Vec<Router>,
) -> Option<(Whole, usize)> {
    if above.len() > MAX_DEPTH || above.contains(router) {
        return None;
    }
    if let Some((whole, height)) = known.get(router) {
        return (above.len() + height <= MAX_DEPTH).then(|| (whole.clone(), *height));
    }
    let mut found: Option<Whole> = None;
    let mut height = 0;
    // Any failure ends the whole reading, so the order of the mounts does not
    // matter.
    for mount in mounts.get(router).into_iter().flatten() {
        let front = match &mount.parent {
            None => String::new(),
            Some(parent) => {
                above.push(router.clone());
                let up = outer(mounts, &(mount.file_id, parent.clone()), known, above);
                above.pop();
                let (up, levels) = up?;
                // A `url_prefix` above replaces the own prefix of the parent,
                // which this mount's prefix holds.
                if up.replaces {
                    return None;
                }
                height = height.max(levels + 1);
                up.prefix
            }
        };
        let whole = Whole {
            prefix: join(mount.style, &front, mount.prefix.as_deref()?),
            replaces: mount.replaces,
        };
        if found.as_ref().is_some_and(|other| *other != whole) {
            return None;
        }
        found = Some(whole);
    }
    let whole = found.unwrap_or_default();
    known.insert(router.clone(), (whole.clone(), height));
    Some((whole, height))
}

/// The mounts by the router that each one mounts.
fn read_mounts(conn: &Connection) -> Result<HashMap<Router, Vec<Mount>>> {
    let mut statement = conn
        .prepare(
            r"SELECT id, file_path FROM project_files WHERE parse_status != 'DELETED'
              ORDER BY replace(file_path, '\', '/'), id",
        )
        .into_diagnostic()?;
    let files: Vec<(i64, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .into_diagnostic()?
        .collect::<rusqlite::Result<_>>()
        .into_diagnostic()?;
    let paths: HashMap<i64, &str> = files
        .iter()
        .map(|(id, path)| (*id, path.as_str()))
        .collect();
    // No manifest is read: the answer comes from the rows alone.
    let index =
        ImportIndex::with_manifests(files.iter().map(|(id, path)| (*id, path.as_str())), |_| {
            None
        });

    let mut statement = conn
        .prepare("SELECT file_id, parent, module, name, prefix, replaces FROM route_mounts")
        .into_diagnostic()?;
    let mut rows = statement.query([]).into_diagnostic()?;
    let mut mounts: HashMap<Router, Vec<Mount>> = HashMap::new();
    let mut test_files: HashMap<i64, bool> = HashMap::new();
    let mut is_test = |file_id: i64| -> Result<bool> {
        let Some(path) = paths.get(&file_id) else {
            return Ok(false);
        };
        if let Some(&known) = test_files.get(&file_id) {
            return Ok(known);
        }
        let test = is_test_path(path) || is_only_for_tests(conn, path)?;
        test_files.insert(file_id, test);
        Ok(test)
    };
    while let Some(row) = rows.next().into_diagnostic()? {
        let file_id: i64 = row.get(0).into_diagnostic()?;
        let Some(from) = paths.get(&file_id) else {
            continue;
        };
        let style = if from.ends_with(".py") {
            Join::Python
        } else if from.ends_with(".rs") {
            Join::Rust
        } else {
            Join::Script
        };
        let module: String = row.get(2).into_diagnostic()?;
        let name: String = row.get(3).into_diagnostic()?;
        let (target, router) = match style {
            Join::Python => match name.split_once('.') {
                // `from a import orders` and `orders.router`: `orders` is a module.
                Some((submodule, router)) => {
                    let dot = if module.ends_with('.') { "" } else { "." };
                    let module = format!("{module}{dot}{submodule}");
                    (index.python_module(file_id, &module), router.to_string())
                }
                None => (index.python_module(file_id, &module), name),
            },
            Join::Script => (index.sole_script_module(file_id, &module), name),
            Join::Rust => (rust_module(&index, file_id, &module, &name), name),
        };
        // A module that leads to no file says nothing about any router.
        let Some(target) = target else {
            continue;
        };
        // A test often mounts a router somewhere else than the product does.
        if is_test(file_id)? && !is_test(target)? {
            continue;
        }
        mounts.entry((target, router)).or_default().push(Mount {
            file_id,
            parent: row.get(1).into_diagnostic()?,
            style,
            prefix: row.get(4).into_diagnostic()?,
            replaces: row.get(5).into_diagnostic()?,
        });
    }
    Ok(mounts)
}

struct Route {
    id: i64,
    file_id: i64,
    path: String,
    framework: String,
    mount_prefix: Option<String>,
    own_prefix: Option<String>,
    router: Option<String>,
    is_dynamic: bool,
}

/// What a path of Axum with a dynamic part has: `{id}`, and `:id` and `*rest` of
/// older versions.
pub(crate) const AXUM_MARKS: [char; 3] = [':', '*', '{'];

/// Writes `mount_prefix` and `is_dynamic` of the routes of the frameworks that
/// have mounts across files, where they differ. Call it inside the transaction
/// that wrote or deleted routes or mounts.
pub(crate) fn compose(conn: &Connection) -> Result<()> {
    let needed: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM route_mounts) \
             OR EXISTS(SELECT 1 FROM api_routes WHERE mount_prefix IS NOT own_prefix)",
            [],
            |row| row.get(0),
        )
        .into_diagnostic()?;
    if !needed {
        return Ok(());
    }
    let mounts = read_mounts(conn)?;

    let mut statement = conn
        .prepare(
            "SELECT id, handler_file_id, path_pattern, framework, mount_prefix, own_prefix, \
             router, is_dynamic FROM api_routes \
             WHERE framework IN ('express', 'fastify', 'flask', 'fastapi', 'Axum')",
        )
        .into_diagnostic()?;
    let routes: Vec<Route> = statement
        .query_map([], |row| {
            Ok(Route {
                id: row.get(0)?,
                file_id: row.get(1)?,
                path: row.get(2)?,
                framework: row.get(3)?,
                mount_prefix: row.get(4)?,
                own_prefix: row.get(5)?,
                router: row.get(6)?,
                is_dynamic: row.get::<_, Option<bool>>(7)?.unwrap_or(false),
            })
        })
        .into_diagnostic()?
        .collect::<rusqlite::Result<_>>()
        .into_diagnostic()?;

    let mut known = HashMap::new();
    for route in routes {
        let marks: &[char] = match route.framework.as_str() {
            "flask" => &['<'],
            "fastapi" => &['{'],
            "Axum" => &AXUM_MARKS,
            _ => &[':', '*'],
        };
        let style = match route.framework.as_str() {
            "flask" | "fastapi" => Join::Python,
            "Axum" => Join::Rust,
            _ => Join::Script,
        };
        let own = route.own_prefix.as_deref().unwrap_or("");
        let whole = route.router.as_ref().and_then(|router| {
            let router = (route.file_id, router.clone());
            outer(&mounts, &router, &mut known, &mut Vec::new())
        });
        let composed = match whole {
            Some((whole, _)) if whole.replaces => whole.prefix,
            Some((whole, _)) if !whole.prefix.is_empty() => join(style, &whole.prefix, own),
            _ => own.to_string(),
        };
        let mount_prefix = Some(composed).filter(|prefix| !prefix.is_empty());
        let dynamic = |part: &str| part.contains(marks);
        let is_dynamic = dynamic(&route.path) || mount_prefix.as_deref().is_some_and(dynamic);
        if mount_prefix != route.mount_prefix || is_dynamic != route.is_dynamic {
            conn.prepare_cached(
                "UPDATE api_routes SET mount_prefix = ?1, is_dynamic = ?2 WHERE id = ?3",
            )
            .into_diagnostic()?
            .execute(rusqlite::params![mount_prefix, is_dynamic, route.id])
            .into_diagnostic()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::derived_rows::derive_file_rows;
    use crate::index::orchestrator::lifecycle::upsert_batch_with_rows;
    use crate::index::types::ProjectFile;
    use crate::state::migrations::get_migrations;
    use crate::state::storage::StorageManager;

    /// Files by id from 1, in order.
    fn store(files: &[&str]) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        for (at, path) in files.iter().enumerate() {
            conn.execute(
                "INSERT INTO project_files (id, file_path, parse_status, last_indexed_at) \
                 VALUES (?1, ?2, 'OK', 'now')",
                rusqlite::params![at as i64 + 1, path],
            )
            .unwrap();
        }
        conn
    }

    fn route(conn: &Connection, file: i64, framework: &str, own: &str, router: &str) {
        let own = Some(own).filter(|own| !own.is_empty());
        conn.execute(
            "INSERT INTO api_routes (method, path_pattern, handler_file_id, framework, \
             mount_prefix, own_prefix, router, last_indexed_at) \
             VALUES ('GET', '/a', ?1, ?2, ?3, ?3, ?4, 'now')",
            rusqlite::params![file, framework, own, router],
        )
        .unwrap();
    }

    fn mount(
        conn: &Connection,
        file: i64,
        parent: Option<&str>,
        module: &str,
        name: &str,
        prefix: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO route_mounts (file_id, parent, module, name, prefix) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![file, parent, module, name, prefix],
        )
        .unwrap();
    }

    fn prefixes(conn: &Connection) -> Vec<String> {
        compose(conn).unwrap();
        let mut statement = conn
            .prepare("SELECT COALESCE(mount_prefix, '') FROM api_routes ORDER BY id")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    const FILES: [&str; 4] = [
        "app.js",
        "routes/api.js",
        "routes/orders.js",
        "tests/a.test.js",
    ];

    fn project(own: &str) -> Connection {
        let conn = store(&FILES);
        route(&conn, 3, "express", own, "default");
        conn
    }

    #[test]
    fn one_mount_and_its_removal() {
        let conn = project("/v1");
        mount(
            &conn,
            1,
            None,
            "./routes/orders",
            "default",
            Some("/orders"),
        );
        assert_eq!(prefixes(&conn), ["/orders/v1"]);
        conn.execute("DELETE FROM route_mounts", []).unwrap();
        assert_eq!(prefixes(&conn), ["/v1"]);
    }

    #[test]
    fn two_levels() {
        let conn = project("");
        mount(
            &conn,
            2,
            Some("default"),
            "./orders",
            "default",
            Some("/orders"),
        );
        mount(&conn, 1, None, "./routes/api", "default", Some("/api"));
        assert_eq!(prefixes(&conn), ["/api/orders"]);
        // A parent that nothing mounts gives no front.
        conn.execute("DELETE FROM route_mounts WHERE file_id = 1", [])
            .unwrap();
        assert_eq!(prefixes(&conn), ["/orders"]);
    }

    #[test]
    fn a_prefix_that_is_not_sure_is_left_out() {
        for (first, second) in [(Some("/a"), Some("/b")), (Some("/a"), None), (None, None)] {
            let conn = project("/own");
            mount(&conn, 1, None, "./routes/orders", "default", first);
            mount(&conn, 2, None, "./orders", "default", second);
            assert_eq!(prefixes(&conn), ["/own"], "{first:?} {second:?}");
        }
        for (name, module) in [("orders", "./routes/orders"), ("default", "./nowhere")] {
            let conn = project("/own");
            mount(&conn, 1, None, module, name, Some("/x"));
            assert_eq!(prefixes(&conn), ["/own"], "{name} {module}");
        }
        // Two mounts that agree are sure.
        let conn = project("");
        mount(&conn, 1, None, "./routes/orders", "default", Some("/a"));
        mount(&conn, 2, None, "./orders", "default", Some("/a"));
        assert_eq!(prefixes(&conn), ["/a"]);
    }

    #[test]
    fn a_circle_gives_nothing() {
        let conn = project("");
        route(&conn, 2, "express", "", "default");
        mount(&conn, 2, Some("default"), "./orders", "default", Some("/o"));
        mount(&conn, 3, Some("default"), "./api", "default", Some("/a"));
        assert_eq!(prefixes(&conn), ["", ""]);
    }

    #[test]
    fn a_mount_in_a_test_counts_only_for_a_test() {
        let conn = project("");
        mount(&conn, 4, None, "../routes/orders", "default", Some("/t"));
        assert_eq!(prefixes(&conn), [""]);
        mount(&conn, 1, None, "./routes/orders", "default", Some("/a"));
        assert_eq!(prefixes(&conn), ["/a"]);
    }

    /// The per-file writer alone, which watch uses.
    #[test]
    fn the_save_order_does_not_change_the_rows() {
        const APP: &str = "const app = require('express')();\n\
                           app.use('/orders', require('./orders'));\n";
        const ORDERS: &str = "const r = require('express').Router();\n\
                              r.post('/', create);\nmodule.exports = r;\n";
        fn save(storage: &mut StorageManager, path: &str, content: &str) {
            let file = ProjectFile {
                id: None,
                file_path: path.to_string(),
                language: Some("JavaScript".to_string()),
                content_hash: Some("h".to_string()),
                git_blob_oid: None,
                file_size: None,
                mtime_ns: None,
                parser_version: "1".to_string(),
                parse_status: "OK".to_string(),
                last_indexed_at: "now".to_string(),
            };
            let rows = derive_file_rows(path, Some("JavaScript"), Some(content), &[]);
            upsert_batch_with_rows(storage, &[file], &[vec![]], &[vec![]], &[Some(rows)]).unwrap();
        }
        fn stored(storage: &StorageManager) -> String {
            storage
                .get_connection()
                .query_row(
                    "SELECT COALESCE(mount_prefix, '') FROM api_routes",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        }
        for order in [
            [("app.js", APP), ("orders.js", ORDERS)],
            [("orders.js", ORDERS), ("app.js", APP)],
        ] {
            let conn = store(&["lib.js"]);
            // A project without a symbol has no routes.
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, \
                 symbol_kind, last_indexed_at) VALUES (1, 'f', 'f', 'Function', 'now')",
                [],
            )
            .unwrap();
            let mut storage = StorageManager::init_from_conn(conn);
            for (path, content) in order {
                save(&mut storage, path, content);
            }
            assert_eq!(stored(&storage), "/orders", "{order:?}");
            save(
                &mut storage,
                "app.js",
                "const app = require('express')();\n",
            );
            assert_eq!(stored(&storage), "", "{order:?}");
        }
    }

    fn save_rust(storage: &mut StorageManager, path: &str, content: &str) {
        let file = ProjectFile {
            id: None,
            file_path: path.to_string(),
            language: Some("Rust".to_string()),
            content_hash: Some("h".to_string()),
            git_blob_oid: None,
            file_size: None,
            mtime_ns: None,
            parser_version: "1".to_string(),
            parse_status: "OK".to_string(),
            last_indexed_at: "now".to_string(),
        };
        let rows = derive_file_rows(path, Some("Rust"), Some(content), &[]);
        upsert_batch_with_rows(storage, &[file], &[vec![]], &[vec![]], &[Some(rows)]).unwrap();
    }

    /// The prefix of each route of a Rust project, by path, after its files are
    /// written one by one in this order.
    fn rust_prefixes(files: &[(&str, &str)]) -> Vec<String> {
        let conn = store(&["other.js"]);
        // A project without a symbol has no routes.
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, \
             symbol_kind, last_indexed_at) VALUES (1, 'f', 'f', 'Function', 'now')",
            [],
        )
        .unwrap();
        let mut storage = StorageManager::init_from_conn(conn);
        for (path, content) in files {
            save_rust(&mut storage, path, content);
        }
        let conn = storage.get_connection();
        let mut statement = conn
            .prepare(
                "SELECT COALESCE(mount_prefix, '') || ' ' || path_pattern FROM api_routes \
                 ORDER BY path_pattern",
            )
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    const USERS: &str = "pub fn router() -> Router { Router::new().route(\"/u\", get(list)) }\n";

    #[test]
    fn rust_mounts_across_three_files_in_any_order() {
        let main = (
            "src/main.rs",
            "mod api;\nfn app() -> Router { Router::new().nest(\"/api/\", api::router()) }\n",
        );
        let api = (
            "src/api/mod.rs",
            "mod users;\nuse self::users::router as people;\n\
             pub fn router() -> Router {\n\
             Router::new().route(\"/h\", get(h)).nest(\"/v1\", people())\n}\n",
        );
        let users = ("src/api/users.rs", USERS);
        for order in [[main, api, users], [users, api, main]] {
            assert_eq!(
                rust_prefixes(&order),
                ["/api/ /h", "/api/v1 /u"],
                "{order:?}"
            );
        }
    }

    #[test]
    fn rust_paths_that_lead_to_one_file() {
        let users = ("src/api/users.rs", USERS);
        for (from, call) in [
            ("src/lib.rs", "crate::api::users::router()"),
            ("src/api/admin.rs", "super::users::router()"),
            ("src/api/mod.rs", "self::users::router()"),
            ("src/web.rs", "crate::api::users::router()"),
        ] {
            let mounting = format!(
                "mod users;\nfn app() -> Router {{ Router::new().nest(\"/a\", {call}) }}\n"
            );
            assert_eq!(
                rust_prefixes(&[users, (from, &mounting)]),
                ["/a /u"],
                "{from} {call}"
            );
        }
    }

    #[test]
    fn a_rust_router_nested_at_the_root_adds_nothing() {
        let main =
            "mod users;\nfn app() -> Router { Router::new().nest(\"/a\", users::router()) }\n";
        for (users, prefix) in [
            (
                "pub fn router() -> Router { Router::new().nest(\"/\", inner()) }\n\
                 fn inner() -> Router { Router::new().route(\"/\", get(list)) }\n",
                "/a /",
            ),
            (
                "pub fn router() -> Router {\n\
                 Router::new().nest(\"/b\", Router::new().nest(\"/\", \
                 Router::new().route(\"/\", get(list))))\n}\n",
                "/a/b /",
            ),
        ] {
            assert_eq!(
                rust_prefixes(&[("src/users.rs", users), ("src/main.rs", main)]),
                [prefix],
                "{users}"
            );
        }
    }

    #[test]
    fn a_rust_mount_that_is_not_sure_changes_nothing() {
        let users = ("src/users.rs", USERS);
        let app = |body: &str| format!("mod users;\nfn app() -> Router {{ {body} }}\n");
        for body in [
            // Merged: no prefix.
            "Router::new().merge(users::router())",
            r#"Router::new().nest("/a", users::router()).nest("/b", users::router())"#,
            r#"Router::new().merge(users::router()).nest("/b", users::router())"#,
            r#"Router::new().nest(PREFIX, users::router())"#,
            r#"Router::new().nest("/a", other::users::router())"#,
            r#"Router::new().nest("/a", crate::nowhere::router())"#,
        ] {
            let main = app(body);
            assert_eq!(
                rust_prefixes(&[users, ("src/main.rs", &main)]),
                [" /u"],
                "{body}"
            );
        }
        // A mount in a test says nothing about the program.
        let test = app(r#"Router::new().nest("/t", crate::users::router())"#);
        assert_eq!(
            rust_prefixes(&[users, ("src/tests/app.rs", &test)]),
            [" /u"]
        );
        // A module that two files can be.
        let main = app(r#"Router::new().nest("/a", users::router())"#);
        let twin = ("src/users/mod.rs", "");
        assert_eq!(
            rust_prefixes(&[users, twin, ("src/main.rs", &main)]),
            [" /u"]
        );
    }

    #[test]
    fn a_flask_url_prefix_replaces_and_python_modules_resolve() {
        let conn = store(&["app.py", "shop/__init__.py", "shop/orders.py"]);
        route(&conn, 3, "flask", "/own", "bp");
        mount(&conn, 1, None, "shop", "orders.bp", Some("/new"));
        conn.execute("UPDATE route_mounts SET replaces = 1", [])
            .unwrap();
        assert_eq!(prefixes(&conn), ["/new"]);
        conn.execute("UPDATE route_mounts SET replaces = 0, prefix = ''", [])
            .unwrap();
        assert_eq!(prefixes(&conn), ["/own"]);
        conn.execute(
            "UPDATE route_mounts SET module = 'shop.orders', name = 'bp', prefix = '/<shop>'",
            [],
        )
        .unwrap();
        assert_eq!(prefixes(&conn), ["/<shop>/own"]);
        let dynamic: bool = conn
            .query_row("SELECT is_dynamic FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert!(dynamic);
    }
}
