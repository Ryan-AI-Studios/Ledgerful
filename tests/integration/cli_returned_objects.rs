//! 0903: a variable that holds what a function of Python returns is linked by
//! the return type of the function. In doubt nothing is linked.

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

/// `file:caller -> file:callee` of every link to an `add` or a `save`.
fn links(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
             || g.file_path || ':' || c.qualified_name FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = s.file_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE c.symbol_name IN ('add', 'save')",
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

const MODELS: &str = r#"from __future__ import annotations

from contextlib import contextmanager
from typing import Optional, Self


class Collection:
    def add(self, x):
        return x


class Client:
    def create_collection(self, name) -> Collection:
        return Collection()

    async def open(self) -> "Collection":
        return Collection()

    @classmethod
    def load(cls) -> Self:
        return cls()

    def copy(self) -> Self:
        return self

    def child(self) -> Client:
        return self

    def session(self) -> Optional[Client]:
        return self

    @property
    def default(self) -> Collection:
        return Collection()

    @contextmanager
    def scoped(self) -> Collection:
        yield Collection()

    def rows(self) -> Collection:
        yield 1

    def local(self):
        coll = self.create_collection("a")
        coll.add(1)


class Special(Client):
    def save(self):
        return 1


class Holder:
    def __init__(self, db: Client):
        self.db = db

    async def use(self):
        coll = await self.db.open()
        coll.add(1)
"#;

/// A class with methods of the same names, so that a link by the name alone
/// would show.
const OTHER: &str = r#"class Basket:
    def add(self, x):
        return x

    def save(self):
        return 2

    def create_collection(self, name) -> "Basket":
        return self
"#;

const FACTORY: &str = r#"from typing import TYPE_CHECKING, Optional

if TYPE_CHECKING:
    from shop.models import Client, Collection


def make() -> "Collection":
    pass


def maybe() -> Optional["Collection"]:
    pass


async def later() -> "Collection | None":
    pass


def boxed() -> "Collection[int]":
    pass


def client() -> "Client":
    pass


def twice() -> "Collection":
    pass


def twice() -> "Collection":
    pass


def unwritten():
    pass


def generic[Collection]() -> Collection:
    pass


def stream() -> "Collection":
    yield 1
"#;

const SAME: &str = r#"from shop.models import Collection


def build() -> Collection:
    return Collection()


def same_file():
    coll = build()
    coll.add(1)
"#;

const APP: &str = r#"import shop.factory as factory
from shop import factory as again
from shop.factory import boxed, client, generic, later, make, maybe, stream, twice, unwritten
from shop.models import Client, Special
from shop.other import Basket


def plain():
    coll = make()
    coll.add(1)


def optional():
    coll = maybe()
    coll.add(1)


def generic_type():
    coll = boxed()
    coll.add(1)


async def awaited():
    coll = await later()
    coll.add(1)


def module():
    coll = factory.make()
    coll.add(1)


def member():
    coll = again.make()
    coll.add(1)


def local_import():
    from shop.factory import make as build

    coll = build()
    coll.add(1)


def method():
    it = Client()
    coll = it.create_collection("a")
    coll.add(1)


def on_construction():
    coll = Client().create_collection("a")
    coll.add(1)


def typed_parameter(it: Client):
    coll = it.create_collection("a")
    coll.add(1)


def three_steps():
    first = client()
    second = first.child()
    third = second.session()
    coll = third.create_collection("a")
    coll.add(1)


def on_class():
    it = Special.load()
    it.save()


def self_below():
    it = Special()
    copied = it.copy()
    copied.save()


def construction_first():
    coll = Basket()
    coll.add(1)


def written_first(it: Client):
    coll: Basket = it.create_collection("a")
    coll.add(1)


def type_that_says_nothing(it: Client):
    coll: object = it.create_collection("a")
    coll.add(1)


# Nothing below is linked.
def not_the_class_below():
    it = Special()
    child = it.child()
    child.save()


async def awaited_without_async():
    coll = await make()
    coll.add(1)


def async_without_await():
    coll = later()
    coll.add(1)


def declared_twice():
    coll = twice()
    coll.add(1)


def without_type():
    coll = unwritten()
    coll.add(1)


def type_parameter():
    coll = generic()
    coll.add(1)


def generator():
    coll = stream()
    coll.add(1)


def a_property(it: Client):
    coll = it.default()
    coll.add(1)


def a_context_manager(it: Client):
    coll = it.scoped()
    coll.add(1)


def a_generator_method(it: Client):
    coll = it.rows()
    coll.add(1)


def a_parameter(make):
    coll = make()
    coll.add(1)


def bound_again():
    coll = make()
    coll = 1
    coll.add(1)


def two_branches(flag):
    if flag:
        coll = Basket()
    else:
        coll = make()
    coll.add(1)


def replaced():
    swapped = make()
    swapped.add = print
    swapped.add(1)


def itself(coll):
    coll = coll.child()
    coll.add(1)
"#;

#[test]
#[allow(non_snake_case)]
fn python_calls_on_a_returned_object_are_linked__slow() {
    let (_tmp, root) = indexed(&[
        ("shop/__init__.py", ""),
        ("shop/models.py", MODELS),
        ("shop/other.py", OTHER),
        ("shop/factory.py", FACTORY),
        ("shop/same.py", SAME),
        ("app.py", APP),
    ]);
    let add = |caller: &str| format!("{caller} -> shop/models.py:Collection.add");
    let basket = |caller: &str| format!("{caller} -> shop/other.py:Basket.add");
    let save = |caller: &str| format!("{caller} -> shop/models.py:Special.save");
    let mut expected: Vec<String> = [
        "app.py:awaited",
        "app.py:generic_type",
        "app.py:local_import",
        "app.py:member",
        "app.py:method",
        "app.py:module",
        "app.py:on_construction",
        "app.py:optional",
        "app.py:plain",
        "app.py:three_steps",
        "app.py:type_that_says_nothing",
        "app.py:typed_parameter",
        "shop/models.py:Client.local",
        "shop/models.py:Holder.use",
        "shop/same.py:same_file",
    ]
    .into_iter()
    .map(add)
    .collect();
    expected.push(basket("app.py:construction_first"));
    expected.push(basket("app.py:written_first"));
    expected.push(save("app.py:on_class"));
    expected.push(save("app.py:self_below"));
    expected.sort();
    assert_eq!(links(&root), expected);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), expected);
}

const ONE: &str = r#"class Collection:
    def add(self, x):
        return x


def make() -> Collection:
    return Collection()
"#;

const USE: &str = r#"from models import make


def use():
    coll = make()
    coll.add(1)
"#;

/// The only method of a name can be linked by other rules too.
#[test]
#[allow(non_snake_case)]
fn a_changed_method_of_a_returned_object_names_its_caller__slow() {
    let (_tmp, root) = indexed(&[("models.py", ONE), ("app.py", USE)]);
    assert_eq!(links(&root), ["app.py:use -> models.py:Collection.add"]);
    write(&root, "models.py", &ONE.replace("return x", "return None"));
    let text = ledgerful(&root, &["change-context", "--json", "--detail", "standard"]);
    let packet: serde_json::Value = serde_json::from_str(&text).unwrap();
    let reasons = packet["riskReasons"].as_array().unwrap();
    assert!(
        reasons
            .iter()
            .filter_map(|reason| reason.as_str())
            .any(|reason| reason.contains("use calls add")),
        "{reasons:?}"
    );
}
