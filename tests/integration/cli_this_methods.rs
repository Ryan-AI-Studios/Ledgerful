//! 0816: `this.name()` and `super.name()` go to the method of the class around,
//! or of the class that it extends.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use camino::Utf8PathBuf;
use ledgerful::config::model::Config;
use ledgerful::index::incremental::IncrementalSyncEngine;
use ledgerful::index::orchestrator::ProjectIndexer;
use ledgerful::state::storage::StorageManager;
use ledgerful::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const BASE: &str = "export class Base {\n\
     \x20 hello() {}\n\
     \x20 static make() {}\n\
     }\n\
     export default class Main {\n\
     \x20 run() {}\n\
     }\n";

const FILES: [(&str, &str); 4] = [
    ("lib/base.js", BASE),
    (
        "lib/cbase.js",
        "class CBase { wave() {} }\nmodule.exports = CBase;\n",
    ),
    (
        "app.js",
        "import { Base } from './lib/base';\n\
         import Main from './lib/base';\n\
         const CBase = require('./lib/cbase');\n\
         class Kid extends Base {\n\
         \x20 go() { this.hello(); super.hello(); this.own(); }\n\
         \x20 own() {}\n\
         \x20 static boot() { this.make(); }\n\
         }\n\
         class Second extends Main { two() { this.run(); } }\n\
         class Third extends CBase { three() { this.wave(); } }\n",
    ),
    (
        "own.js",
        "export class Own {\n\
         \x20 #secret() { this.plain(); }\n\
         \x20 plain() {}\n\
         \x20 open() { this.#secret(); setTimeout(this.tick); return this.step.bind(this); }\n\
         \x20 tick() {}\n\
         \x20 step() {}\n\
         \x20 field = () => this.plain();\n\
         }\n\
         function List() {}\n\
         List.prototype.push = function () { this.grow(); };\n\
         List.prototype.grow = function () {};\n\
         class Far { lost() {} }\n\
         class Near { m() { this.lost(); } }\n",
    ),
];

/// The links into `lib/base.js`, by the line of `hello`.
const OF_BASE: [&str; 3] = [
    "app.js:Kid.boot -> lib/base.js:Base.make:3",
    "app.js:Kid.go -> lib/base.js:Base.hello:2",
    "app.js:Second.two -> lib/base.js:Main.run:6",
];

const OTHERS: [&str; 8] = [
    "app.js:Kid.go -> app.js:Kid.own:6",
    "app.js:Third.three -> lib/cbase.js:CBase.wave:1",
    "own.js:List.push -> own.js:List.grow:11",
    "own.js:Own.#secret -> own.js:Own.plain:3",
    "own.js:Own.field -> own.js:Own.plain:3",
    "own.js:Own.open -> own.js:Own.#secret:2",
    "own.js:Own.open -> own.js:Own.step:6",
    "own.js:Own.open -> own.js:Own.tick:5",
];

fn all_links() -> Vec<&'static str> {
    let mut all: Vec<&str> = OF_BASE.iter().chain(&OTHERS).copied().collect();
    all.sort_unstable();
    all
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
}

fn rows(root: &Path, sql: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn.prepare(sql).unwrap();
    let mut rows: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows.sort();
    rows
}

/// `file:caller -> file:callee:line` of every link.
fn links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                || g.file_path || ':' || c.qualified_name || ':' || c.line_start \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = e.callee_file_id",
    )
}

#[test]
#[allow(non_snake_case)]
fn this_and_super_go_to_the_method_of_the_class__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write(".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in FILES {
        write(path, content);
    }
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    assert_eq!(links(&root), all_links());
    // The marks are not stored.
    let marked = "SELECT evidence FROM structural_edges \
                  WHERE evidence LIKE '% #this:%' OR evidence LIKE '% #super:%'";
    assert_eq!(rows(&root, marked), Vec::<String>::new());

    for (path, content) in FILES {
        write(path, &format!("{content}// edited\n"));
    }
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), all_links());

    // Only the base file changes: the method goes, and comes back.
    write("lib/base.js", &BASE.replace("hello()", "other()"));
    ledgerful(&root, &["index", "--incremental"]);
    let without: Vec<&str> = all_links()
        .into_iter()
        .filter(|link| !link.contains("Base.hello"))
        .collect();
    assert_eq!(links(&root), without);
    write("lib/base.js", BASE);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), all_links());

    let utf8 = Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let database = root.join(".ledgerful/state/ledger.db");
    let storage = StorageManager::init(&database).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8.clone());
    // The base class alone, then the classes with their callers.
    for paths in [
        &["lib/base.js"][..],
        &["app.js", "lib/base.js", "lib/cbase.js", "own.js"],
    ] {
        for (path, content) in FILES {
            if paths.contains(&path) {
                write(path, content);
            }
        }
        let events = paths.iter().map(|path| WatchEvent {
            path: utf8.join(path),
            kind: WatchEventKind::Modify,
        });
        engine
            .process_batch(&WatchBatch::new(events.collect()))
            .unwrap();
        assert_eq!(links(&root), all_links(), "{paths:?}");
    }
}
