//! 0818: a call of a method goes to the class that the code names, and one with
//! the name of a built-in method to no other.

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

const FILES: [(&str, &str); 18] = [
    (
        "lib/kit.js",
        "export class Kit {\n\
         \x20 static build() {}\n\
         \x20 static get() {}\n\
         \x20 filter() {}\n\
         \x20 spin() {}\n\
         }\n\
         export default class Main { static make() {} }\n\
         export { Kit as Box };\n",
    ),
    (
        "lib/list.js",
        "class List { static from() {} push() {} }\nmodule.exports = List;\n",
    ),
    // Another pair of the names of `Kit.build`: the import says which it is.
    (
        "lib/other.js",
        "export class Kit { static build() {} static get() {} }\n",
    ),
    (
        "barrel.js",
        "export * from './lib/kit';\nexport { default as Main2 } from './lib/kit';\n",
    ),
    (
        "app.js",
        "import Main, { Kit, Box as B } from './lib/kit';\n\
         import { Kit as K2, Main2 } from './barrel';\n\
         function named() { Kit.build(); }\n\
         function renamed() { B.get(); }\n\
         function passed() { K2.get(); Main2.make(); }\n\
         function whole() { Main.make(); }\n\
         function made() { new Kit().filter(1); }\n\
         function hidden(Kit) { Kit.build(); new Kit().filter(1); }\n\
         function builtin(x) { x.a().filter(1); [].push(1); x.b().get(); }\n\
         function unique(x) { x.a().spin(); }\n\
         function missing() { Kit.nothing(); }\n",
    ),
    (
        "common.js",
        "const List = require('./lib/list');\n\
         const { Kit } = require('./lib/other');\n\
         function whole() { List.from(); new List().push(1); }\n\
         function part() { Kit.build(); }\n\
         function inside() { const Li = require('./lib/list'); new Li().push(1); }\n\
         function hidden(Kit) { Kit.get(); }\n\
         function local() { class Bag { add() {} } new Bag().add(1); }\n",
    ),
    (
        "own.js",
        "class Own { get() {} }\n\
         function own() { new Own().get(); }\n",
    ),
    // The class inside `mock` is another one than the imported one.
    (
        "shadow.js",
        "import { Kit } from './lib/kit';\n\
         function mock() { class Kit { static build() {} } return Kit; }\n\
         function real() { Kit.build(); }\n",
    ),
    // Ways to load a class that are followed, or that keep the rule by name.
    (
        "lib/tin.js",
        "class Tin { static from() {} add() {} }\nmodule.exports.Tin = Tin;\n",
    ),
    (
        "lazy.js",
        "const Tin = require('./lib/tin').Tin;\n\
         function direct() { Tin.from(); new Tin().add(1); }\n\
         function inner() { const T = require('./lib/tin')['Tin']; T.from(); }\n",
    ),
    (
        "maybe.js",
        "const Tin = (load() && require('./lib/tin').Tin) || {};\n\
         function maybe() { Tin.from(); }\n",
    ),
    // A file that hands on a class without its name.
    (
        "lib/all.js",
        "const tin = require('./tin');\nmodule.exports = { ...tin };\n",
    ),
    (
        "spread.js",
        "const { Tin } = require('./lib/all');\nfunction spread() { Tin.from(); }\n",
    ),
    // `index.js` hands on a whole module.
    (
        "lib/tin2.js",
        "class Tin2 { static from() {} }\nmodule.exports = Tin2;\n",
    ),
    (
        "pack/index.js",
        "module.exports = require('../lib/tin2');\n",
    ),
    (
        "whole.js",
        "const Tin2 = require('./pack');\nfunction whole() { Tin2.from(); }\n",
    ),
    // The local of the name is another one than the import of the file.
    (
        "outer.js",
        "const { Tin } = require('./lib/tin');\n\
         function assigned() { let Tin; Tin = new Map(); Tin.from(); }\n\
         function foreign() { const Tin = require('pkg'); Tin.from(); }\n\
         function outer() { Tin.from(); }\n",
    ),
    // What a parameter or a local hides is not the class of the file.
    (
        "hides.js",
        "class Jar { get() {} }\n\
         function param(Jar) { new Jar().get(); }\n\
         function local() { const Jar = make(); new Jar().get(); }\n\
         function real() { new Jar().get(); }\n",
    ),
];

const LINKS: [&str; 27] = [
    "app.js:made -> lib/kit.js:Kit.filter:4",
    "app.js:made -> lib/kit.js:Kit:1",
    "app.js:named -> lib/kit.js:Kit.build:2",
    "app.js:passed -> lib/kit.js:Kit.get:3",
    "app.js:passed -> lib/kit.js:Main.make:7",
    "app.js:renamed -> lib/kit.js:Kit.get:3",
    "app.js:unique -> lib/kit.js:Kit.spin:5",
    "app.js:whole -> lib/kit.js:Main.make:7",
    "common.js:inside -> lib/list.js:List.push:1",
    "common.js:inside -> lib/list.js:List:1",
    "common.js:local -> common.js:Bag.add:7",
    "common.js:part -> lib/other.js:Kit.build:1",
    "common.js:whole -> lib/list.js:List.from:1",
    "common.js:whole -> lib/list.js:List.push:1",
    "common.js:whole -> lib/list.js:List:1",
    "hides.js:real -> hides.js:Jar.get:1",
    "lazy.js:direct -> lib/tin.js:Tin.add:1",
    "lazy.js:direct -> lib/tin.js:Tin.from:1",
    "lazy.js:direct -> lib/tin.js:Tin:1",
    "lazy.js:inner -> lib/tin.js:Tin.from:1",
    "maybe.js:maybe -> lib/tin.js:Tin.from:1",
    "outer.js:outer -> lib/tin.js:Tin.from:1",
    "own.js:own -> own.js:Own.get:1",
    "own.js:own -> own.js:Own:1",
    "shadow.js:real -> lib/kit.js:Kit.build:2",
    "spread.js:spread -> lib/tin.js:Tin.from:1",
    "whole.js:whole -> lib/tin2.js:Tin2.from:1",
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
fn a_method_is_called_on_the_class_that_the_code_names__slow() {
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
    // The marks of the resolver are not stored.
    let marks = "SELECT evidence FROM structural_edges WHERE instr(evidence, ' #') > 0";
    assert_eq!(rows(&root, marks), Vec::<String>::new());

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
    // The classes alone, then with their callers.
    for paths in [
        &["lib/kit.js", "lib/list.js"][..],
        &[
            "app.js",
            "barrel.js",
            "common.js",
            "lib/kit.js",
            "lib/list.js",
            "own.js",
        ],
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

#[test]
#[allow(non_snake_case)]
fn a_method_that_an_unknown_call_may_reach_is_not_unused__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write(".git/info/exclude", "home/\n.ledgerful/\n");
    write(
        "src/index.ts",
        "import './own';\nexport function main() { helper(); }\nfunction helper() {}\n",
    );
    write(
        "src/own.ts",
        "class Own { used() {} get() {} find() {} add() {} at() {} never() {} }\n\
         function make() { return new Own(); }\n\
         function run() { const own = make(); own.used(); own.get(1); }\n\
         run();\n\
         const top = make();\n\
         top.find();\n\
         on('x', () => { top.add(); });\n\
         const byKey = { ['k']() { top.at(0); } };\n",
    );
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    let args = ["dead-code", "--json", "--threshold", "0"];
    let (stdout, stderr, code) = run_cli_isolated(&root, &args);
    assert_eq!(code, 0, "{stderr}");
    let answer: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let mut unreachable: Vec<&str> = answer["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| {
            finding["factors"]
                .as_array()
                .is_some_and(|all| all.iter().any(|one| one == "unreachableFromEntrypoints"))
        })
        .map(|finding| finding["symbolName"].as_str().unwrap())
        .collect();
    unreachable.sort_unstable();
    assert_eq!(unreachable, ["never"]);
}
