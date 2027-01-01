//! 0822: `new Kit()` in a script and `Kit()` in Python are calls of the
//! constructor of the class, when the code surely names one class that has it.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use camino::Utf8PathBuf;
use ledgerful::config::model::Config;
use ledgerful::index::incremental::IncrementalSyncEngine;
use ledgerful::index::orchestrator::ProjectIndexer;
use ledgerful::state::storage::StorageManager;
use ledgerful::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const SCRIPTS: [(&str, &str); 8] = [
    (
        "lib/kit.js",
        "export class Kit { constructor(a) {} }\n\
         export default class Main { constructor() {} }\n",
    ),
    (
        "lib/list.js",
        "class List { constructor() {} }\nmodule.exports = List;\n",
    ),
    (
        "lib/sub.js",
        "import { Kit } from './kit';\n\
         export class Sub extends Kit {}\n\
         export class Over extends Kit { constructor() { super(1); } }\n",
    ),
    (
        "lib/other.js",
        "class Other { constructor() {} }\nmodule.exports = Other;\n",
    ),
    // A base class that the file binds more than once gives no link.
    (
        "shade.js",
        "const Base = require('./lib/list');\n\
         function shaded() { const Base = require('./lib/other'); class In extends Base { constructor() { super(); } } }\n\
         function only() { const Low = require('./lib/other'); class Sole extends Low { constructor() { super(); } } }\n\
         class Two { constructor() {} }\n\
         function inside() { const Two = require('./lib/other'); class Part extends Two { constructor() { super(); } } }\n",
    ),
    ("barrel.js", "export { Kit as Box } from './lib/kit';\n"),
    (
        "app.js",
        "import Main, { Kit } from './lib/kit';\n\
         import { Box } from './barrel';\n\
         import * as ns from './lib/kit';\n\
         import { Sub, Over } from './lib/sub';\n\
         const List = require('./lib/list');\n\
         function run() { new Kit(1); }\n\
         function renamed() { new Box(1); }\n\
         function main() { new Main(); }\n\
         function spaced() { new ns.Kit(1); }\n\
         function loaded() { new List(); }\n\
         function inner() { const L = require('./lib/list'); new L(); }\n\
         function over() { new Over(); }\n\
         function inherited() { new Sub(); }\n\
         function hidden(Kit) { new Kit(1); }\n\
         function local() { const Kit = make(); new Kit(1); }\n\
         function deep() { new ns.a.Kit(); new this.constructor(); }\n\
         function built() { new Map(); new Date(); new Error('x'); }\n\
         new Kit(2);\n",
    ),
    (
        "own.js",
        "class Own { constructor() {} static make() { return new Own(); } }\n\
         class Mid extends Own {}\n\
         function mid() { new Mid(); }\n\
         class Twice { constructor() {} }\n\
         function shadow() { class Twice { constructor() {} } new Twice(); }\n\
         function twice() { new Twice(); }\n\
         const Anon = class { constructor() {} };\n\
         function anon() { new Anon(); }\n\
         function load() {}\n\
         function loading() { new load(); }\n",
    ),
];

const SCRIPT_LINKS: [&str; 13] = [
    "app.js:inherited -> lib/sub.js:Sub",
    "app.js:inner -> lib/list.js:List.constructor",
    "app.js:loaded -> lib/list.js:List.constructor",
    "app.js:main -> lib/kit.js:Main.constructor",
    "app.js:over -> lib/sub.js:Over.constructor",
    "app.js:renamed -> lib/kit.js:Kit.constructor",
    "app.js:run -> lib/kit.js:Kit.constructor",
    "app.js:spaced -> lib/kit.js:Kit.constructor",
    "lib/sub.js:Over.constructor -> lib/kit.js:Kit.constructor",
    "own.js:Own.make -> own.js:Own.constructor",
    "own.js:loading -> own.js:load",
    "own.js:mid -> own.js:Own.constructor",
    "shade.js:Sole.constructor -> lib/other.js:Other.constructor",
];

const PYTHON: [(&str, &str); 3] = [
    ("pkg/__init__.py", "from .kit import Kit\n"),
    (
        "pkg/kit.py",
        "class Kit:\n\
         \x20   def __init__(self, a):\n\
         \x20       pass\n\
         \n\
         class Meta(metaclass=type):\n\
         \x20   def __init__(self):\n\
         \x20       pass\n\
         \n\
         @register\n\
         class Deco:\n\
         \x20   def __init__(self):\n\
         \x20       pass\n\
         \n\
         class Made:\n\
         \x20   def __new__(cls):\n\
         \x20       return object.__new__(cls)\n\
         \n\
         class Oops(Exception):\n\
         \x20   def __init__(self, a):\n\
         \x20       pass\n",
    ),
    (
        "app.py",
        "from abc import ABC\n\
         from pkg.kit import Kit, Meta, Deco, Made, Oops\n\
         from pkg import Kit as K\n\
         import pkg.kit as lib\n\
         \n\
         class Sub(Kit):\n\
         \x20   def __init__(self):\n\
         \x20       super().__init__(1)\n\
         \n\
         class Plain(Kit):\n\
         \x20   pass\n\
         \n\
         class Abstract(Kit, ABC):\n\
         \x20   pass\n\
         \n\
         def abstract():\n\
         \x20   Abstract()\n\
         \n\
         def run():\n\
         \x20   Kit(1)\n\
         \n\
         def renamed():\n\
         \x20   K(1)\n\
         \n\
         def module():\n\
         \x20   lib.Kit(1)\n\
         \n\
         def sub():\n\
         \x20   Sub()\n\
         \n\
         def plain():\n\
         \x20   Plain()\n\
         \n\
         def refused():\n\
         \x20   Meta()\n\
         \x20   Deco()\n\
         \x20   Made()\n\
         \n\
         def raised():\n\
         \x20   raise Oops(1)\n\
         \n\
         def hidden(K):\n\
         \x20   K(1)\n",
    ),
];

const PYTHON_LINKS: [&str; 9] = [
    "app.py:Sub.__init__ -> pkg/kit.py:Kit.__init__",
    // `ABC` of Python is no further base (0898).
    "app.py:abstract -> pkg/kit.py:Kit.__init__",
    "app.py:module -> pkg/kit.py:Kit.__init__",
    "app.py:plain -> pkg/kit.py:Kit.__init__",
    "app.py:raised -> pkg/kit.py:Oops.__init__",
    // `Made` has a `__new__` only (0902).
    "app.py:refused -> pkg/kit.py:Made.__new__",
    "app.py:renamed -> pkg/kit.py:Kit.__init__",
    "app.py:run -> pkg/kit.py:Kit.__init__",
    "app.py:sub -> app.py:Sub.__init__",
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

fn project(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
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

/// `file:caller -> file:callee` of every link.
fn links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                || g.file_path || ':' || c.qualified_name \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = e.callee_file_id",
    )
}

/// `file -> callee` of every use outside a function.
fn file_uses(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT f.file_path || ' -> ' || c.qualified_name \
         FROM file_uses u \
         JOIN project_files f ON f.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id",
    )
}

fn marks(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT evidence FROM structural_edges WHERE instr(evidence, ' #') > 0",
    )
}

#[test]
#[allow(non_snake_case)]
fn new_of_a_script_is_a_call_of_the_constructor__slow() {
    let (_tmp, root) = project(&SCRIPTS);
    assert_eq!(links(&root), SCRIPT_LINKS);
    assert_eq!(file_uses(&root), ["app.js -> Kit.constructor"]);
    assert_eq!(marks(&root), Vec::<String>::new());
}

#[test]
#[allow(non_snake_case)]
fn a_call_of_a_python_class_is_a_call_of_its_init__slow() {
    let (_tmp, root) = project(&PYTHON);
    assert_eq!(links(&root), PYTHON_LINKS);
    assert_eq!(marks(&root), Vec::<String>::new());
}

/// A class that gains or loses its constructor: as after a full build.
#[test]
#[allow(non_snake_case)]
fn a_constructor_comes_and_goes_with_an_incremental_index__slow() {
    let with = "export class Kit { constructor() {} }\n";
    let without = "export class Kit {}\n";
    let app = "import { Kit } from './kit';\nexport function run() { new Kit(); }\n";
    let linked = ["app.js:run -> kit.js:Kit.constructor"];
    // Without one the class itself is the target (0899).
    let made = ["app.js:run -> kit.js:Kit"];
    let (_tmp, root) = project(&[("kit.js", without), ("app.js", app)]);
    assert_eq!(links(&root), made);
    write(&root, "kit.js", with);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), linked);

    // `watch` reads only the class: its callers keep a link that is still there.
    let utf8 = Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let database = root.join(".ledgerful/state/ledger.db");
    let storage = StorageManager::init(&database).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8.clone());
    let mut change = |content: &str| {
        write(&root, "kit.js", content);
        let event = WatchEvent {
            path: utf8.join("kit.js"),
            kind: WatchEventKind::Modify,
        };
        engine.process_batch(&WatchBatch::new(vec![event])).unwrap();
    };
    change(&format!("{with}// edited\n"));
    assert_eq!(links(&root), linked);
    change(without);
    assert_eq!(links(&root), Vec::<String>::new());

    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), made);

    // A constructor that `watch` has read is linked with the next `index`.
    change(with);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), linked);
}

/// What `change-context` says of the risk after `from` became `to` in `path`.
fn told(files: &[(&str, &str)], path: &str, from: &str, to: &str) -> String {
    let (_tmp, root) = project(files);
    let content = files.iter().find(|file| file.0 == path).unwrap().1;
    write(&root, path, &content.replacen(from, to, 1));
    let stdout = ledgerful(&root, &["change-context", "--json"]);
    let answer: Value = serde_json::from_str(stdout.trim()).unwrap();
    answer["agentSummary"]["riskOneLiner"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
#[allow(non_snake_case)]
fn a_changed_constructor_of_a_script_names_its_user__slow() {
    let files = [
        ("kit.js", "export class Kit {\n  constructor(a) {}\n}\n"),
        (
            "app.js",
            "import { Kit } from './kit';\nexport function run() { new Kit(1); }\n",
        ),
    ];
    let line = told(&files, "kit.js", "constructor(a)", "constructor(a, b)");
    assert!(
        line.starts_with("high: signature of constructor changed, run still calls it"),
        "{line}"
    );
}

#[test]
#[allow(non_snake_case)]
fn a_changed_init_of_python_names_its_user__slow() {
    let files = [
        (
            "kit.py",
            "class Kit:\n    def __init__(self, a):\n        pass\n",
        ),
        ("app.py", "from kit import Kit\n\ndef run():\n    Kit(1)\n"),
    ];
    let line = told(&files, "kit.py", "self, a", "self, a, b");
    assert!(
        line.starts_with("high: signature of __init__ changed, run still calls it"),
        "{line}"
    );
}
