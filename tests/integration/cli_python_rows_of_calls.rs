//! 0908: a method that is called on what a call gives, as in
//! `Search().rank(1).where(2)`, is that of the class the row leads to, and no
//! longer the only method of the project with the name.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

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

fn indexed(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "base");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

fn database(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db")).unwrap()
}

/// `caller -> file:callee` of every link to one of the methods asked about.
fn links(root: &Path) -> Vec<String> {
    let conn = database(root);
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT s.qualified_name || ' -> ' || g.file_path || ':' \
             || c.qualified_name FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE c.symbol_name IN ('where', 'rank', 'only', 'near', 'step', 'last', \
             'cursor', 'make_db', 'run', 'stop')",
        )
        .unwrap();
    let mut rows: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows.sort();
    rows
}

const LIB: &str = r#"from typing import Self


class Search:
    def where(self, x) -> "Search":
        return self

    def rank(self, x) -> "Search":
        return self

    def only(self):
        pass


class Sub(Search):
    def near(self):
        pass


class Fluent:
    def step(self) -> Self:
        return self


class Deeper(Fluent):
    def last(self):
        pass


class Db:
    def cursor(self) -> Search:
        return Search()


def make() -> Search:
    return Search()


def untyped():
    return None


async def later() -> Search:
    return Search()
"#;

/// A class with methods of the same names, so that a name alone says nothing.
const OTHER: &str = r#"class Other:
    def where(self, x):
        pass

    def rank(self, x):
        pass

    def only(self):
        pass

    def near(self):
        pass

    def step(self):
        pass

    def last(self):
        pass

    def cursor(self):
        pass
"#;

const APP: &str = r#"import pypika
from pypika import Query

import lib
from lib import Db, Deeper, Search, Sub, later, make, untyped


def construction():
    Search().rank(1).where(2)


def through_module():
    lib.Search().rank(1).where(2)


def returned():
    make().rank(1).where(2)


def returned_through_module():
    lib.make().where(1)


def brackets():
    (Search().rank(1)).where(2)


def named():
    (s := make()).where(1)


def lines():
    (Search()
        .rank(1)
        .where(2))


def from_above():
    Sub().where(1)
    Sub().near()


def as_self():
    Deeper().step().step().last()


async def awaited():
    (await later()).where(1)


class Holder:
    def __init__(self):
        self.db = Db()

    def field(self):
        self.db.cursor().where(1)

    def own(self):
        self.make_db().cursor().where(1)

    def make_db(self) -> Db:
        return Db()


def variable():
    s = Search()
    s.rank(1).where(2)


def held_row():
    s = Search().rank(1)
    s.where(2)


def five_steps():
    Search().rank(1).rank(2).rank(3).rank(4).rank(5).where(6)


def six_steps():
    Search().rank(1).rank(2).rank(3).rank(4).rank(5).rank(6).where(7)


class Child(Search):
    def go(self):
        super().rank(1).where(2)


# Nothing below says a class.
def outside_class():
    Query().where(1)


def outside_class_method():
    Query.from_(1).where(1)


def outside_module():
    pypika.make().where(1)


def untyped_call():
    untyped().where(1)


def untyped_row():
    untyped().rank(1).where(2)


def unknown_name(q):
    q.other().where(1)


async def awaited_without_async():
    (await make()).where(1)


def literals():
    "a".where(1)
    f"a".where(1)
    [1].where(1)
    {1: 2}.where(1)
    {1}.where(1)
    (1,).where(1)
    (-1).where(1)
    [x for x in ()].where(1)
    (x for x in ()).where(1)


def unknown_classes(kit):
    type(kit)().where(1)
    getattr(kit, "a")().where(1)
    Search[int]().where(1)
    kit.__class__().where(1)
    (yield kit).where(1)
    if (found := pypika.make(kit)).where(1):
        (made := untyped()).where(1)
"#;

/// Objects that are no call and no literal keep the rule of the name.
const BY_NAME: &str = r#"def index(rows):
    rows[0].only()


def either(a, b):
    (a or b).only()
"#;

const LINKS: &[&str] = &[
    "Child.go -> lib.py:Search.rank",
    "Holder.field -> lib.py:Db.cursor",
    "Holder.field -> lib.py:Search.where",
    "Holder.own -> app.py:Holder.make_db",
    "Holder.own -> lib.py:Db.cursor",
    "Holder.own -> lib.py:Search.where",
    "as_self -> lib.py:Deeper.last",
    "as_self -> lib.py:Fluent.step",
    "awaited -> lib.py:Search.where",
    "brackets -> lib.py:Search.rank",
    "brackets -> lib.py:Search.where",
    "construction -> lib.py:Search.rank",
    "construction -> lib.py:Search.where",
    "five_steps -> lib.py:Search.rank",
    "five_steps -> lib.py:Search.where",
    "from_above -> lib.py:Search.where",
    "from_above -> lib.py:Sub.near",
    "held_row -> lib.py:Search.rank",
    "held_row -> lib.py:Search.where",
    "lines -> lib.py:Search.rank",
    "lines -> lib.py:Search.where",
    "named -> lib.py:Search.where",
    "returned -> lib.py:Search.rank",
    "returned -> lib.py:Search.where",
    "returned_through_module -> lib.py:Search.where",
    "six_steps -> lib.py:Search.rank",
    "through_module -> lib.py:Search.rank",
    "through_module -> lib.py:Search.where",
    "variable -> lib.py:Search.rank",
    "variable -> lib.py:Search.where",
];

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("lib.py", LIB),
        ("other.py", OTHER),
        ("app.py", APP),
        ("by_name.py", BY_NAME),
    ]
}

#[test]
#[allow(non_snake_case)]
fn a_row_of_calls_links_the_class_it_leads_to__slow() {
    let (_tmp, root) = indexed(&files());
    assert_eq!(links(&root), LINKS);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);
}

/// Only here did the guess link, as one class has each name.
#[test]
#[allow(non_snake_case)]
fn a_row_without_a_class_is_not_linked_to_the_only_method__slow() {
    let mut files = files();
    files.retain(|(path, _)| *path != "other.py");
    let (_tmp, root) = indexed(&files);
    let mut expected: Vec<&str> = LINKS.to_vec();
    expected.extend([
        "either -> lib.py:Search.only",
        "index -> lib.py:Search.only",
    ]);
    expected.sort_unstable();
    assert_eq!(links(&root), expected);
}

#[test]
#[allow(non_snake_case)]
fn an_index_of_the_release_before_is_read_again__slow() {
    let mut files = files();
    files.retain(|(path, _)| *path != "other.py");
    let (_tmp, root) = indexed(&files);
    let fresh = links(&root);
    // The link by the name that the release before stored.
    let changed = database(&root)
        .execute(
            "UPDATE structural_edges SET resolution_status = 'RESOLVED', unresolved_callee = NULL, \
             callee_symbol_id = (SELECT id FROM project_symbols \
             WHERE qualified_name = 'Search.where'), \
             callee_file_id = (SELECT file_id FROM project_symbols \
             WHERE qualified_name = 'Search.where') \
             WHERE evidence = 'method_call:untyped().where(1)'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    database(&root)
        .execute_batch(
            "UPDATE index_metadata SET value = '26' WHERE key = 'script_facts'; \
             UPDATE index_metadata SET value = '45' WHERE key = 'call_graph_built';",
        )
        .unwrap();
    assert_ne!(links(&root), fresh);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), fresh);
}

/// A decorator or metaclass that leaves the methods as they are (0905).
#[test]
#[allow(non_snake_case)]
fn a_class_above_that_changes_no_method_is_passed__slow() {
    let lib = r#"from abc import ABCMeta
from typing import Protocol, runtime_checkable


@runtime_checkable
class Runner(Protocol):
    def run(self):
        pass


class Checked(Runner):
    pass


class Abstract(metaclass=ABCMeta):
    def stop(self):
        pass


class Concrete(Abstract):
    pass
"#;
    let app = r#"from lib import Checked, Concrete


def at_once():
    Checked().run()
    Concrete().stop()


def held():
    checked = Checked()
    checked.run()
    concrete = Concrete()
    concrete.stop()
"#;
    let other =
        "class Other:\n    def run(self):\n        pass\n\n    def stop(self):\n        pass\n";
    let (_tmp, root) = indexed(&[("lib.py", lib), ("app.py", app), ("other.py", other)]);
    assert_eq!(
        links(&root),
        [
            "at_once -> lib.py:Abstract.stop",
            "at_once -> lib.py:Runner.run",
            "held -> lib.py:Abstract.stop",
            "held -> lib.py:Runner.run",
        ]
    );
}

/// Python methods are not protected by a call without a known target, so one
/// that only the guess linked is listed as after `x = make_it()`.
#[test]
#[allow(non_snake_case)]
fn dead_code_treats_a_call_on_a_call_as_one_on_its_variable__slow() {
    let kit = "class Kit:\n    def _by_call(self):\n        pass\n\n    def _by_variable(self):\n        pass\n\n    def _never(self):\n        pass\n";
    let app = r#"from outside import make_it


def used():
    return 1


def main():
    used()
    make_it()._by_call()
    x = make_it()
    x._by_variable()


if __name__ == "__main__":
    main()
"#;
    let (_tmp, root) = indexed(&[("kit.py", kit), ("app.py", app)]);
    let text = ledgerful(&root, &["dead-code", "--json", "--threshold", "0.1"]);
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut found: Vec<&str> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|finding| finding["symbolName"].as_str())
        .collect();
    found.sort_unstable();
    // Both are unknown since 0909, as the calls have no known target.
    assert_eq!(found, ["_never"]);
}
