//! 0815: a function that a script writes on the prototype of one of its own
//! functions or classes, or on that name itself, is its method.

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

const FILES: [(&str, &str); 5] = [
    (
        "lib/list.js",
        "function List() {}\n\
         List.prototype.push = function (x) { note(x); };\n\
         List.prototype.each = function each(n) { return n ? each(n - 1) : 0; };\n\
         List.prototype.only = function () {};\n\
         List.of = function () {};\n\
         var proto = List.prototype;\n\
         proto.peek = function () { this.push(1); };\n\
         List.prototype.map = function () {};\n\
         function note(x) {}\n\
         function fill() { List.of(); List.map(); }\n\
         module.exports = List;\n",
    ),
    (
        "app.js",
        "const List = require('./lib/list');\n\
         function made() { List.of(); List.only(); }\n\
         function chained(x) { x.make().only(); x.make().push(1); [].map(); }\n\
         function unknown(list) { list.push(1); }\n\
         exports.go = function go() { go(); };\n",
    ),
    // Nothing says which `List` it is: a built-in name stays unlinked, another
    // one goes by the rule of a static method of a class.
    (
        "c.js",
        "function loose() { List.of(); List.map(); }\n\
         function named() { List.only(); }\n",
    ),
    // Two files with one `Kit.open`: each means its own.
    (
        "k1.js",
        "class Kit { static open() {} }\nfunction one() { Kit.open(); }\n",
    ),
    (
        "k2.js",
        "function Kit() {}\nKit.open = () => {};\nfunction two() { Kit.open(); }\n",
    ),
];

const LINKS: [&str; 12] = [
    "app.js:chained -> lib/list.js:List.only:4",
    "app.js:go -> app.js:go:5",
    "app.js:made -> lib/list.js:List.of:5",
    "app.js:made -> lib/list.js:List.only:4",
    "c.js:named -> lib/list.js:List.only:4",
    "k1.js:one -> k1.js:Kit.open:1",
    "k2.js:two -> k2.js:Kit.open:2",
    "lib/list.js:List.each -> lib/list.js:List.each:3",
    "lib/list.js:List.peek -> lib/list.js:List.push:2",
    "lib/list.js:List.push -> lib/list.js:note:9",
    "lib/list.js:fill -> lib/list.js:List.map:8",
    "lib/list.js:fill -> lib/list.js:List.of:5",
];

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
fn a_method_written_on_a_prototype_is_in_the_graph__slow() {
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
    assert_eq!(links(&root), LINKS);

    for (path, content) in FILES {
        write(path, &format!("{content}// edited\n"));
    }
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);

    let utf8 = Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let database = root.join(".ledgerful/state/ledger.db");
    let storage = StorageManager::init(&database).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8.clone());
    // The methods alone, then with their callers.
    for paths in [
        &["lib/list.js"][..],
        &["app.js", "c.js", "k1.js", "k2.js", "lib/list.js"],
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
        assert_eq!(links(&root), LINKS, "{paths:?}");
    }
}
