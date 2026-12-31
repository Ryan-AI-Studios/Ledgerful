//! 0889: a route shows the prefix that another file mounts it under, and the
//! rows of an incremental index are those of a fresh one.

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::{TempDir, tempdir};

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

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

/// An indexed project of these files.
fn indexed(files: &[(&str, &str)]) -> (TempDir, std::path::PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(&root, ".git/info/exclude", "home/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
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

/// The project before and after edits of the app file only.
struct Project<'a> {
    app: &'a str,
    app_path: &'a str,
    router: (&'a str, &'a str),
    mounted: &'a str,
    /// Without the mount.
    alone: &'a str,
}

impl Project<'_> {
    fn check(&self) {
        let (path, router) = self.router;
        let (_tmp, root) = indexed(&[(self.app_path, self.app), (path, router)]);
        assert_eq!(routes(&root), [self.mounted]);

        let moved = self
            .app
            .replace("'/orders'", "'/shop'")
            .replace("\"/orders\"", "\"/shop\"");
        assert_ne!(moved, self.app);
        write(&root, self.app_path, &moved);
        ledgerful(&root, &["index", "--incremental"]);
        let incremental = routes(&root);
        assert_eq!(incremental, [self.mounted.replace("/orders", "/shop")]);
        let (_other, fresh) = indexed(&[(self.app_path, &moved), (path, router)]);
        assert_eq!(incremental, routes(&fresh));

        let unmounted: String = self
            .app
            .lines()
            .filter(|line| !line.contains("/orders"))
            .map(|line| format!("{line}\n"))
            .collect();
        write(&root, self.app_path, &unmounted);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(routes(&root), [self.alone]);

        write(&root, self.app_path, self.app);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(routes(&root), [self.mounted]);
        fs::remove_file(root.join(self.app_path)).unwrap();
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(routes(&root), [self.alone]);
    }
}

#[test]
#[allow(non_snake_case)]
fn an_express_router_of_another_file_has_its_prefix__slow() {
    Project {
        app_path: "app.js",
        app: "const express = require('express');\n\
              const orders = require('./routes/orders');\n\
              const app = express();\n\
              app.use('/orders', orders);\n",
        router: (
            "routes/orders.js",
            "const router = require('express').Router();\n\
             function createOrder(req, res) {\n  res.end();\n}\n\
             router.post('/new', createOrder);\n\
             module.exports = router;\n",
        ),
        mounted: "POST /orders/new",
        alone: "POST /new",
    }
    .check();
}

#[test]
#[allow(non_snake_case)]
fn change_reports_show_the_prefix_of_the_mount__slow() {
    let router = "const router = require('express').Router();\n\
         function createOrder(req, res) {\n  res.end();\n}\n\
         function cancelOrder(req, res) {\n  res.end();\n}\n\
         router.post('/', createOrder);\n\
         router.delete('/', cancelOrder);\n\
         module.exports = router;\n";
    let (_tmp, root) = indexed(&[
        (
            "app.js",
            "const express = require('express');\n\
             const orders = require('./routes/orders');\n\
             const app = express();\n\
             app.use('/orders', orders);\n",
        ),
        ("routes/orders.js", router),
    ]);
    let edited = router
        .replacen("res.end()", "res.end('new')", 1)
        .replace("router.delete('/', cancelOrder);\n", "");
    write(&root, "routes/orders.js", &edited);

    let report: Value =
        serde_json::from_str(&ledgerful(&root, &["change-context", "--json"])).unwrap();
    let flows = report["affectedFlows"]["flows"].as_array().unwrap();
    assert!(!flows.is_empty(), "{report:#}");
    for flow in flows {
        assert_eq!(flow["pathPattern"], "/", "{report:#}");
        assert_eq!(flow["mountPrefix"], "/orders", "{report:#}");
    }
    let reasons = report["riskReasons"].to_string();
    for reason in [
        "Public API route change: POST /orders/",
        "Public API removal: DELETE /orders/",
    ] {
        assert!(reasons.contains(reason), "{reason}: {report:#}");
    }
}

#[test]
#[allow(non_snake_case)]
fn change_reports_name_the_mount_of_the_router_of_the_route__slow() {
    // Two blueprints of one file with the same path. Flask serves neither
    // `/old/new` nor `/admin/new`: the prefix of the mount replaces them.
    let router = "from flask import Blueprint\n\
         bp = Blueprint(\"orders\", __name__, url_prefix=\"/old\")\n\
         admin = Blueprint(\"admin\", __name__, url_prefix=\"/admin\")\n\n\n\
         @bp.post(\"/new\")\n\
         def create_order():\n    return {}\n\n\n\
         @admin.post(\"/new\")\n\
         def create_as_admin():\n    return {}\n\n\n\
         @bp.get(\"/gone\")\n\
         def gone():\n    return {}\n";
    let (_tmp, root) = indexed(&[
        (
            "app.py",
            "from flask import Flask\n\
             from routes.orders import admin, bp\n\
             app = Flask(__name__)\n\
             app.register_blueprint(bp, url_prefix=\"/orders\")\n\
             app.register_blueprint(admin, url_prefix=\"/api/staff\")\n",
        ),
        ("routes/orders.py", router),
    ]);
    let edited = router.replace("return {}", "return {\"id\": 1}").replace(
        "@bp.get(\"/gone\")\n",
        "@admin.get(\"/added\")\ndef added():\n    return {}\n\n\n",
    );
    write(&root, "routes/orders.py", &edited);

    let report: Value = serde_json::from_str(&ledgerful(
        &root,
        &["change-context", "--json", "--detail", "standard"],
    ))
    .unwrap();
    let reasons = report["riskReasons"].to_string();
    for reason in [
        "Public API route change: POST /orders/new",
        "Public API route change: POST /api/staff/new",
        "Public API route added: GET /api/staff/added",
        "Public API removal: GET /orders/gone",
    ] {
        assert!(reasons.contains(reason), "{reason}: {report:#}");
    }
    for own in [" /old", " /admin"] {
        assert!(!reasons.contains(own), "{own}: {report:#}");
    }
}

#[test]
#[allow(non_snake_case)]
fn a_fastify_plugin_of_another_file_has_its_prefix__slow() {
    Project {
        app_path: "app.js",
        app: "const app = require('fastify')();\n\
              app.register(require('./routes/orders'), { prefix: '/orders' });\n",
        router: (
            "routes/orders.js",
            "async function createOrder() {}\n\
             module.exports = async function (fastify) {\n\
             \x20 fastify.post('/new', createOrder);\n\
             };\n",
        ),
        mounted: "POST /orders/new",
        alone: "POST /new",
    }
    .check();
}

#[test]
#[allow(non_snake_case)]
fn a_fastapi_router_of_another_file_has_its_prefix__slow() {
    Project {
        app_path: "app.py",
        app: "from fastapi import FastAPI\n\
              from routes import orders\n\
              app = FastAPI()\n\
              app.include_router(orders.router, prefix=\"/orders\")\n",
        router: (
            "routes/orders.py",
            "from fastapi import APIRouter\n\
             router = APIRouter()\n\n\n\
             @router.post(\"/new\")\n\
             def create_order():\n    return {}\n",
        ),
        mounted: "POST /orders/new",
        alone: "POST /new",
    }
    .check();
}

#[test]
#[allow(non_snake_case)]
fn a_flask_blueprint_of_another_file_has_its_prefix__slow() {
    Project {
        app_path: "app.py",
        app: "from flask import Flask\n\
              from routes.orders import bp\n\
              app = Flask(__name__)\n\
              app.register_blueprint(bp, url_prefix=\"/orders\")\n",
        router: (
            "routes/orders.py",
            "from flask import Blueprint\n\
             bp = Blueprint(\"orders\", __name__, url_prefix=\"/old\")\n\n\n\
             @bp.post(\"/new\")\n\
             def create_order():\n    return {}\n",
        ),
        mounted: "POST /orders/new",
        alone: "POST /old/new",
    }
    .check();
}
