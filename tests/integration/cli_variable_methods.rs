//! 0845: `kit = Kit(); kit.run()` of Python and `const kit = new Kit();
//! kit.run()` of a script go to the method of the class that the object is made
//! of.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const KIT_PY: &str = r#"from dataclasses import dataclass
import registry


class Kit:
    def run(self):
        pass


@dataclass
class Data:
    name: str = ""

    def run(self):
        pass


class Init:
    def __init__(self):
        pass

    def run(self):
        pass


@registry.register
class Wrapped:
    def run(self):
        pass


class Prop:
    @property
    def run(self):
        return print


class Patched:
    def run(self):
        pass


Patched.run = print
"#;

const APP_PY: &str = r#"from kit import Kit, Data, Init, Wrapped, Prop, Patched
from kit import Kit as Renamed
from outside import External


class Own:
    def run(self):
        pass


class Child(Own):
    pass


class Based(Kit):
    pass


def plain():
    kit = Kit()
    kit.run()


def chained():
    Kit().run()


def data():
    item = Data()
    item.run()


def init():
    item = Init()
    item.run()


def renamed():
    item = Renamed()
    item.run()


def own():
    item = Own()
    item.run()


def child():
    item = Child()
    item.run()


def based():
    item = Based()
    item.run()


def wrapped():
    item = Wrapped()
    item.run()


def prop():
    item = Prop()
    item.run()


def patched():
    item = Patched()
    item.run()


def assigned():
    odd = Kit()
    odd.run = print
    odd.run()
"#;

/// Another `run`, so that the name alone says nothing.
const OTHER_PY: &str = "class Other:\n    def run(self):\n        pass\n";

const PY_LINKS: [&str; 8] = [
    "app.py:based -> kit.py:Kit.run",
    "app.py:chained -> kit.py:Kit.run",
    "app.py:child -> app.py:Own.run",
    "app.py:data -> kit.py:Data.run",
    "app.py:init -> kit.py:Init.run",
    "app.py:own -> app.py:Own.run",
    "app.py:plain -> kit.py:Kit.run",
    "app.py:renamed -> kit.py:Kit.run",
];

const KIT_TS: &str = "export class Kit {\n  run() {}\n}\n\
    export class Getter {\n  get run() { return () => 1; }\n}\n\
    export class Other {\n  run() {}\n}\n";

const APP_TS: &str = "import { Kit, Getter } from './kit';\n\
    import { Kit as Renamed } from './kit';\n\
    class Own { run() {} }\n\
    class Child extends Own {}\n\
    class Based extends Kit {}\n\
    class Shade { run() {} }\n\
    export function plain() { const kit = new Kit(); kit.run(); }\n\
    export function renamed() { let kit = new Renamed(); kit.run(); }\n\
    export function own() { var kit = new Own(); kit.run(); }\n\
    export function child() { const kit = new Child(); kit.run(); }\n\
    export function based() { const kit = new Based(); kit.run(); }\n\
    export function getter() { const kit = new Getter(); kit.run(); }\n\
    export function shadow(Shade: any) { const kit = new Shade(); kit.run(); }\n\
    export function external() { const kit = new External(); kit.run(); }\n";

/// A file that imports nothing.
const ALONE_JS: &str = "class Alone { run() {} }\n\
    function alone() { const kit = new Alone(); kit.run(); }\n";

const TS_LINKS: [&str; 6] = [
    "alone.js:alone -> alone.js:Alone.run",
    "app.ts:based -> kit.ts:Kit.run",
    "app.ts:child -> app.ts:Own.run",
    "app.ts:own -> app.ts:Own.run",
    "app.ts:plain -> kit.ts:Kit.run",
    "app.ts:renamed -> kit.ts:Kit.run",
];

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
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

/// `file:caller -> file:callee` of every link to a `run`.
fn links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                || g.file_path || ':' || c.qualified_name \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = e.callee_file_id \
         WHERE c.symbol_name = 'run'",
    )
}

#[test]
#[allow(non_snake_case)]
fn a_variable_of_python_calls_the_method_of_its_class__slow() {
    let (_tmp, root) = project(&[
        ("kit.py", KIT_PY),
        ("app.py", APP_PY),
        ("other.py", OTHER_PY),
    ]);
    assert_eq!(links(&root), PY_LINKS);
    // What is not sure keeps its name.
    let kept = "SELECT DISTINCT unresolved_callee FROM structural_edges \
                WHERE unresolved_callee = 'item.run'";
    assert_eq!(rows(&root, kept), ["item.run"]);
}

#[test]
#[allow(non_snake_case)]
fn a_variable_of_a_script_calls_the_method_of_its_class__slow() {
    let (_tmp, root) = project(&[
        ("kit.ts", KIT_TS),
        ("app.ts", APP_TS),
        ("alone.js", ALONE_JS),
    ]);
    assert_eq!(links(&root), TS_LINKS);
}

#[test]
#[allow(non_snake_case)]
fn a_miss_is_not_linked_to_the_only_method_of_the_name__slow() {
    let kit = "class Unrelated:\n    def run(self):\n        pass\n";
    let app = "from outside import External\n\ndef go():\n    kit = External()\n    kit.run()\n";
    let (_tmp, root) = project(&[("kit.py", kit), ("app.py", app)]);
    assert_eq!(links(&root), Vec::<String>::new());
    let stored = "SELECT unresolved_callee || ' ' || resolution_status FROM structural_edges \
                  WHERE unresolved_callee LIKE '%run'";
    assert_eq!(rows(&root, stored), ["kit.run UNRESOLVED"]);
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_links_as_a_full_one_after_the_class_changed__slow() {
    let app = "from kit import Kit\n\ndef go():\n    kit = Kit()\n    kit.run()\n";
    let plain = "class Kit:\n    def run(self):\n        pass\n";
    let wrapped = format!("@register\n{plain}");
    let linked = ["app.py:go -> kit.py:Kit.run"];
    let (_tmp, root) = project(&[("kit.py", &wrapped), ("app.py", app)]);
    assert_eq!(links(&root), Vec::<String>::new());

    for (content, expected) in [(plain, &linked[..]), (wrapped.as_str(), &[][..])] {
        write(&root, "kit.py", content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {content}");
    }
}
