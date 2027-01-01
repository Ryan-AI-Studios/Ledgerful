//! 0817: a name that an import gives goes to what the other file gives out
//! under the imported name, whatever the importing file calls it.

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

const FILES: [(&str, &str); 27] = [
    ("lib/whole.js", "module.exports = function whole() {};\n"),
    ("lib/fn.js", "export default function load() {}\n"),
    ("lib/anon.js", "export default function () {}\n"),
    ("lib/arrow.js", "export default () => 1;\n"),
    ("lib/named.js", "const f = () => 1;\nexport default f;\n"),
    ("lib/as.js", "function g() {}\nexport { g as default };\n"),
    ("lib/other.js", "export function load() {}\n"),
    ("lib/renamed.js", "export { load as go } from './other';\n"),
    ("lib/passed.js", "export { default } from './fn';\n"),
    (
        "lib/taken.js",
        "import { load } from './other';\nexport default load;\n",
    ),
    ("lib/stars.js", "export * from './other';\n"),
    // `run` is private: the default is `start`.
    (
        "lib/private.js",
        "function run() {}\nexport default function start() {}\n",
    ),
    (
        "lib/common.js",
        "function load() {}\nfunction go() {}\nmodule.exports = { go: load };\n",
    ),
    (
        "lib/wrapped.js",
        "function Button() {}\nexport default memo(Button);\n",
    ),
    ("lib/class.js", "export default class K {}\n"),
    ("lib/row.jsx", "export function Row() {}\n"),
    ("lib/view.jsx", "export default function View() {}\n"),
    ("lib/kit.js", "export const Kit = { Header() {} };\n"),
    ("two/a.js", "export function twice() {}\n"),
    ("two/b.js", "export function twice() {}\n"),
    ("two/all.js", "export * from './a';\nexport * from './b';\n"),
    ("loop/a.js", "export { spin } from './b';\n"),
    ("loop/b.js", "export { spin } from './a';\n"),
    (
        "app.jsx",
        "import a from './lib/fn';\n\
         import b from './lib/anon';\n\
         import c from './lib/arrow';\n\
         import d from './lib/named';\n\
         import e from './lib/as';\n\
         import { default as h } from './lib/passed';\n\
         import { go } from './lib/renamed';\n\
         import t from './lib/taken';\n\
         import { load as s } from './lib/stars';\n\
         import run from './lib/private';\n\
         import V from './lib/view';\n\
         import * as ns from './lib/row';\n\
         const { go: r } = require('./lib/common');\n\
         export function plain() { a(); }\n\
         export function anonymous() { b(); }\n\
         export function arrow() { c(); }\n\
         export function declared() { d(); }\n\
         export function listed() { e(); }\n\
         export function passed() { h(); }\n\
         export function renamed() { go(); }\n\
         export function taken() { t(); }\n\
         export function starred() { s(); }\n\
         export function privately() { run(); }\n\
         export function required() { r(); }\n\
         export function made() { new a(); }\n\
         export function inside() { const { go: i } = require('./lib/common'); i(); }\n\
         export function member() { const m = require('./lib/other').load; m(); }\n\
         export function handedLocal(list) { const { go: j } = require('./lib/common'); return list.map(j); }\n\
         export function taggedLocal() { const Row = require('./lib/row').Row; return <Row />; }\n\
         export function wholeLocal() { const w = require('./lib/whole'); w(); }\n\
         { const z = require('./lib/other').load; z(); }\n\
         export function tagged() { return <V />; }\n\
         export function dotted() { return <ns.Row />; }\n\
         export function valued(list) { return list.map(b); }\n\
         export function hidden(a, ns) { a(); return <ns.Row />; }\n\
         c();\n",
    ),
    // Nothing here has one sure function.
    (
        "no.jsx",
        "import Other from './lib/wrapped';\n\
         import Made from './lib/class';\n\
         import { twice } from './two/all';\n\
         import { spin } from './loop/a';\n\
         import pkg from 'pkg';\n\
         import { Kit } from './lib/kit';\n\
         export function wrapped() { Other(); }\n\
         export function classed() { new Made(); }\n\
         export function both() { twice(); }\n\
         export function cycle() { spin(); }\n\
         export function packaged() { pkg(); }\n\
         export function object() { return <Kit.Header />; }\n\
         export function reassigned(list) { let q = require('./lib/other').load; q = null; q(); list.map(q); }\n\
         export function sometimes(c) { let s; if (c) { s = require('./lib/other').load; } s(); }\n\
         export function either(c) { const u = c ? require('./lib/other').load : null; u(); }\n",
    ),
    // A wrapped default stays linked by the name of its function.
    (
        "same.js",
        "import Button from './lib/wrapped';\nexport function wrapper() { Button(); }\n",
    ),
    (
        "types.ts",
        "import type a from './lib/fn';\nexport function typed() { a(); }\n",
    ),
];

const LINKS: [&str; 22] = [
    "app.jsx:anonymous -> lib/anon.js:lib.anon.default:1",
    "app.jsx:arrow -> lib/arrow.js:lib.arrow.default:1",
    "app.jsx:declared -> lib/named.js:f:1",
    "app.jsx:dotted -> lib/row.jsx:Row:1",
    "app.jsx:handedLocal -> lib/common.js:load:1",
    "app.jsx:inside -> lib/common.js:load:1",
    "app.jsx:listed -> lib/as.js:g:1",
    "app.jsx:made -> lib/fn.js:load:1",
    "app.jsx:member -> lib/other.js:load:1",
    "app.jsx:passed -> lib/fn.js:load:1",
    "app.jsx:plain -> lib/fn.js:load:1",
    "app.jsx:privately -> lib/private.js:start:2",
    "app.jsx:renamed -> lib/other.js:load:1",
    "app.jsx:required -> lib/common.js:load:1",
    "app.jsx:starred -> lib/other.js:load:1",
    "app.jsx:tagged -> lib/view.jsx:View:1",
    "app.jsx:taggedLocal -> lib/row.jsx:Row:1",
    "app.jsx:taken -> lib/other.js:load:1",
    "app.jsx:valued -> lib/anon.js:lib.anon.default:1",
    "app.jsx:wholeLocal -> lib/whole.js:lib.whole.whole:1",
    "no.jsx:classed -> lib/class.js:K:1",
    "same.js:wrapper -> lib/wrapped.js:Button:1",
];

/// The uses outside any function.
const USES: [&str; 3] = [
    "app.jsx -> lib/arrow.js:lib.arrow.default",
    "app.jsx -> lib/other.js:load",
    "lib/wrapped.js -> lib/wrapped.js:Button",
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

fn uses(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT f.file_path || ' -> ' || g.file_path || ':' || c.qualified_name \
         FROM file_uses u \
         JOIN project_files f ON f.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         JOIN project_files g ON g.id = c.file_id",
    )
}

#[test]
#[allow(non_snake_case)]
fn an_imported_name_goes_to_what_the_other_file_gives_out__slow() {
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
    assert_eq!(uses(&root), USES);
    // A link of a local is stored as one of an import of the file.
    let unlike = "SELECT evidence FROM structural_edges \
         WHERE callee_symbol_id IS NOT NULL AND (call_kind = 'DYNAMIC' OR confidence <> 1.0)";
    assert_eq!(rows(&root, unlike), Vec::<String>::new());

    for (path, content) in FILES {
        write(path, &format!("{content}// edited\n"));
    }
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);
    assert_eq!(uses(&root), USES);

    let utf8 = Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let database = root.join(".ledgerful/state/ledger.db");
    let storage = StorageManager::init(&database).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8.clone());
    // Files that give names alone, then with their callers.
    for paths in [
        &["lib/anon.js", "lib/fn.js", "lib/other.js", "lib/renamed.js"][..],
        &[
            "app.jsx",
            "lib/anon.js",
            "lib/fn.js",
            "lib/other.js",
            "lib/renamed.js",
            "no.jsx",
            "same.js",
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
        assert_eq!(uses(&root), USES, "{paths:?}");
        assert_eq!(rows(&root, unlike), Vec::<String>::new(), "{paths:?}");
    }
}
