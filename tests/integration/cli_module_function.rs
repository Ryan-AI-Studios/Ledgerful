//! 0814: a script whose `module.exports` is one function has that function, and a
//! file that takes the module as a value reaches it under any name.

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

const FILES: [(&str, &str); 21] = [
    // Its own name is seen inside it only.
    (
        "lib/load.js",
        "module.exports = function load(a) {\n  helper();\n  return a ? load(a - 1) : 0;\n};\n\
         function helper() {}\nfunction again() { return load(1); }\n",
    ),
    (
        "lib/anon.js",
        "module.exports = (a) => twice(a);\nfunction twice(a) { return a; }\n",
    ),
    (
        "lib/list.js",
        "module.exports = List;\nfunction List() {}\n",
    ),
    // The declared `walk` keeps the name.
    (
        "lib/tree.js",
        "function walk() {}\nmodule.exports = function walk(n) { walk(n); };\n",
    ),
    // A file and a folder of one name.
    ("lib/both.js", "module.exports = function () {};\n"),
    ("lib/both/index.js", "module.exports = function () {};\n"),
    (
        "lib/dir/index.js",
        "module.exports = function () { tail(); };\nfunction tail() {}\n",
    ),
    (
        "lib/wrapped.js",
        "module.exports = wrap(function () {});\nfunction wrap(f) { return f; }\n",
    ),
    (
        "app.js",
        "const run = require('./lib/load');\n\
         const arrow = require('./lib/anon');\n\
         const Stack = require('./lib/list');\n\
         const walker = require('./lib/tree');\n\
         const two = require('./lib/both');\n\
         const dir = require('./lib/dir');\n\
         const wrapped = require('./lib/wrapped');\n\
         const { load: picked } = require('./lib/load');\n\
         const { load } = require('./lib/load');\n\
         function direct() { run(1); }\n\
         function inline() { require('./lib/load')(2); }\n\
         function built() { return new Stack(); }\n\
         function handed(list) { return list.map(arrow); }\n\
         function walks() { walker(1); }\n\
         function folder() { dir(); }\n\
         function doubt() { two(); require('./lib/both')(); }\n\
         function none() { wrapped(); }\n\
         function destructured() { picked(); load(); }\n\
         function property() { run.load(); require('./lib/load').load(); }\n\
         function spelled(lib) { lib.load.load(); }\n\
         function chained(x) { return x.make().default(); }\n\
         function no_default() { arrow.default(); require('./lib/anon').default(); }\n",
    ),
    (
        "top.js",
        "const boot = require('./lib/load');\nboot(1);\nrequire('./lib/dir')();\n",
    ),
    (
        "page.jsx",
        "import View from './lib/load';\nimport { default as Other } from './lib/anon';\n\
         export function Page() { return <><View /><Other /></>; }\n",
    ),
    (
        "esm.ts",
        "import start from './lib/load';\nexport function go() { start(1); }\n",
    ),
    ("stray.js", "function stray() { default(); }\n"),
    ("other.js", "export function elsewhere() { load(); }\n"),
    // The own name is that of `exports.count` too.
    (
        "lib/self.js",
        "module.exports = exports.count = function count(n) { return n ? count(n - 1) : 0; };\n",
    ),
    // The module stays the function, with more properties.
    (
        "lib/kept.js",
        "module.exports = function kept() {};\n\
         module.exports = Object.assign(module.exports, { a: 1 });\n",
    ),
    (
        "given.js",
        "export default function () {}\nexport class Given { default() {} }\n",
    ),
    // Its `default` is no function, or another one.
    (
        "value.js",
        "module.exports = function () {};\nmodule.exports.default = 42;\n",
    ),
    (
        "maybe.js",
        "if (process) { module.exports = function () {}; }\nexports.default = 42;\n",
    ),
    (
        "branched.js",
        "if (process) { module.exports = function () {}; }\nexports.default = function () {};\n",
    ),
    (
        "user.js",
        "const kept = require('./lib/kept');\nconst given = require('./given');\n\
         function keeps() { kept(); }\nfunction asks() { given.default(); require('./given').default(); }\n\
         const value = require('./value');\nconst maybe = require('./maybe');\n\
         function wrong() { value.default(); require('./value').default(); }\n\
         function unsure() { maybe.default(); require('./maybe').default(); }\n\
         const branched = require('./branched');\n\
         function branches() { require('./branched').default(); }\n\
         function by_name() { branched.default(); }\n",
    ),
];

const LINKS: [&str; 18] = [
    "app.js:built -> lib/list.js:List:2",
    "app.js:direct -> lib/load.js:lib.load.load:1",
    "app.js:folder -> lib/dir/index.js:lib.dir.index.default:1",
    "app.js:handed -> lib/anon.js:lib.anon.default:1",
    "app.js:inline -> lib/load.js:lib.load.load:1",
    "app.js:walks -> lib/tree.js:lib.tree.default:2",
    "esm.ts:go -> lib/load.js:lib.load.load:1",
    "lib/anon.js:lib.anon.default -> lib/anon.js:twice:2",
    "lib/dir/index.js:lib.dir.index.default -> lib/dir/index.js:tail:2",
    "lib/load.js:lib.load.load -> lib/load.js:helper:5",
    "lib/load.js:lib.load.load -> lib/load.js:lib.load.load:1",
    "lib/self.js:count -> lib/self.js:count:1",
    "lib/tree.js:lib.tree.default -> lib/tree.js:lib.tree.default:2",
    "page.jsx:Page -> lib/anon.js:lib.anon.default:1",
    "page.jsx:Page -> lib/load.js:lib.load.load:1",
    "user.js:asks -> given.js:given.default:1",
    "user.js:branches -> branched.js:default:2",
    "user.js:keeps -> lib/kept.js:lib.kept.kept:1",
];

/// What `top.js` and `lib/wrapped.js` use outside any function.
const USES: [&str; 3] = [
    "lib/wrapped.js -> lib/wrapped.js:wrap",
    "top.js -> lib/dir/index.js:lib.dir.index.default",
    "top.js -> lib/load.js:lib.load.load",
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
fn a_module_that_is_a_function_is_reached_under_any_name__slow() {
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

    // An edit of a caller and of the module, which stays the same function.
    let edit = |path: &str| {
        let content = FILES.iter().find(|file| file.0 == path).unwrap().1;
        write(path, &format!("{content}// edited\n"));
    };
    edit("app.js");
    edit("lib/load.js");
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);
    assert_eq!(uses(&root), USES);

    let utf8 = Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let database = root.join(".ledgerful/state/ledger.db");
    let storage = StorageManager::init(&database).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8.clone());
    let mut modified = |paths: &[&str]| {
        let events = paths.iter().map(|path| WatchEvent {
            path: utf8.join(path),
            kind: WatchEventKind::Modify,
        });
        engine
            .process_batch(&WatchBatch::new(events.collect()))
            .unwrap();
    };
    // The module alone, then with its caller.
    write("lib/load.js", FILES[0].1);
    modified(&["lib/load.js"]);
    assert_eq!(links(&root), LINKS);
    assert_eq!(uses(&root), USES);
    write("app.js", FILES[8].1);
    modified(&["app.js", "lib/load.js"]);
    assert_eq!(links(&root), LINKS);
    assert_eq!(uses(&root), USES);

    // The module is another function now: `watch` does not keep the old link.
    write(
        "lib/list.js",
        "module.exports = Other;\nfunction List() {}\nfunction Other() {}\n",
    );
    modified(&["lib/list.js"]);
    drop(engine);
    let watched = links(&root);
    assert!(
        !watched.iter().any(|link| link.starts_with("app.js:built ")),
        "{watched:?}"
    );
    ledgerful(&root, &["index", "--analyze-graph"]);
    let built = links(&root);
    assert!(
        built
            .iter()
            .any(|link| link == "app.js:built -> lib/list.js:Other:3"),
        "{built:?}"
    );
}
