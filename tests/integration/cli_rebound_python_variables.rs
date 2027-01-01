//! 0905: a Python variable with several bindings is linked when each of them
//! leads to the same method. `runtime_checkable` and `metaclass=ABCMeta` keep
//! the methods of a class.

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

/// `file:caller -> file:callee` of every link to an `add` or an `__init__`.
fn links(root: &Path) -> Vec<String> {
    let conn = database(root);
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
             || g.file_path || ':' || c.qualified_name FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = s.file_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE c.symbol_name IN ('add', '__init__')",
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

import abc
import typing
from abc import ABCMeta
from typing import Protocol, runtime_checkable

import typing_extensions

from shop.registry import Registry


class Collection:
    def add(self, x):
        return x


class Client:
    def create_collection(self, name) -> Collection:
        return Collection()

    def get_collection(self, name) -> Collection:
        return Collection()


class Chain:
    def next(self) -> Chain:
        return self

    def add(self, x):
        return x


@runtime_checkable
class Bare(Protocol):
    def add(self, x): ...


@typing.runtime_checkable
class Dotted(Protocol):
    def add(self, x): ...


@typing_extensions.runtime_checkable
class Extended(Protocol):
    def add(self, x): ...


class Abstract(metaclass=ABCMeta):
    def __init__(self):
        pass

    def add(self, x):
        return x


class Spelled(metaclass=abc.ABCMeta):
    def add(self, x):
        return x


class Registered(metaclass=Registry):
    def add(self, x):
        return x
"#;

const REGISTRY: &str = "class Registry(type):\n    pass\n";

/// A class with a method of the same name, so that a link by the name alone
/// would show.
const OTHER: &str = r#"class Basket:
    def add(self, x):
        return x
"#;

const FACTORY: &str = r#"from shop.models import Collection


def make() -> Collection:
    return Collection()
"#;

const APP: &str = r#"from typing import Optional

import shop.models as lib
from shop.factory import make
from shop.models import (
    Abstract,
    Bare,
    Chain,
    Client,
    Collection,
    Dotted,
    Extended,
    Registered,
    Spelled,
)
from shop.other import Basket


def same_return_type(client: Client):
    coll = client.create_collection("a")
    coll = client.get_collection("a")
    coll.add(1)


def none_first(flag):
    coll = None
    if flag:
        coll = Collection()
    coll.add(1)


def typed_parameter(coll: Optional[Collection] = None):
    if coll is None:
        coll = Collection()
    coll.add(1)


def typed_variable(flag):
    coll: Collection = None
    if flag:
        coll = Collection()
    coll.add(1)


def construction_and_return_type():
    coll = Collection()
    coll = make()
    coll.add(1)


def behind_its_module():
    coll = lib.Collection()
    coll = Collection()
    coll.add(1)


def bound_after_the_call_too():
    coll = Collection()
    coll.add(1)
    coll = make()


def runtime_checkable_bare(it: Bare):
    it.add(1)


def runtime_checkable_dotted(it: Dotted):
    it.add(1)


def runtime_checkable_extended(it: Extended):
    it.add(1)


def abstract_object():
    it = Abstract()
    it.add(1)


def spelled_metaclass(it: Spelled):
    it.add(1)


def another_metaclass(it: Registered):
    it.add(1)


def two_classes(flag):
    coll = Collection()
    if flag:
        coll = Basket()
    coll.add(1)


def a_loop_too(items):
    coll = Collection()
    for coll in items:
        pass
    coll.add(1)


def a_context_too(path):
    coll = Collection()
    with open(path) as coll:
        pass
    coll.add(1)


def a_tuple_too(pair):
    coll = Collection()
    coll, other = pair
    coll.add(1)


def an_import_too():
    coll = Collection()
    import coll
    coll.add(1)


def a_def_too():
    coll = Collection()

    def coll():
        pass

    coll.add(1)


def deleted_too():
    gone = Collection()
    del gone
    gone = Collection()
    gone.add(1)


def augmented_too():
    coll = Collection()
    coll += 1
    coll.add(1)


def a_value_too(other):
    coll = Collection()
    coll = other
    coll.add(1)


def declared_global():
    global shared
    shared.add(1)


shared = Collection()
shared = Collection()


def from_around():
    outer = Collection()

    def change():
        nonlocal outer
        outer = Collection()

    outer.add(1)


def an_untyped_parameter(coll):
    coll = Collection()
    coll.add(1)


def only_after_the_call():
    coll = None
    coll.add(1)
    coll = Collection()


def only_none():
    coll = None
    coll.add(1)


def itself():
    link = Chain()
    link = link.next()
    link.add(1)


def nine_bindings():
    coll = Collection()
    coll = Collection()
    coll = Collection()
    coll = Collection()
    coll = Collection()
    coll = Collection()
    coll = Collection()
    coll = Collection()
    coll = Collection()
    coll.add(1)
"#;

#[test]
#[allow(non_snake_case)]
fn python_calls_on_a_rebound_variable_are_linked__slow() {
    let (_tmp, root) = indexed(&[
        ("shop/__init__.py", ""),
        ("shop/models.py", MODELS),
        ("shop/registry.py", REGISTRY),
        ("shop/other.py", OTHER),
        ("shop/factory.py", FACTORY),
        ("app.py", APP),
    ]);
    let to = |caller: &str, method: &str| format!("app.py:{caller} -> shop/models.py:{method}");
    let mut expected: Vec<String> = [
        "same_return_type",
        "none_first",
        "typed_parameter",
        "typed_variable",
        "construction_and_return_type",
        "behind_its_module",
        "bound_after_the_call_too",
    ]
    .into_iter()
    .map(|caller| to(caller, "Collection.add"))
    .collect();
    expected.extend([
        to("runtime_checkable_bare", "Bare.add"),
        to("runtime_checkable_dotted", "Dotted.add"),
        to("runtime_checkable_extended", "Extended.add"),
        to("abstract_object", "Abstract.add"),
        to("abstract_object", "Abstract.__init__"),
        to("spelled_metaclass", "Spelled.add"),
    ]);
    expected.sort();
    assert_eq!(links(&root), expected);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), expected);

    // An index of the version before reads the files again and ends the same.
    database(&root)
        .execute_batch(
            "DELETE FROM structural_edges; \
             UPDATE index_metadata SET value = '24' WHERE key = 'script_facts'; \
             UPDATE index_metadata SET value = '43' WHERE key = 'call_graph_built';",
        )
        .unwrap();
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), expected);
}

const ONE: &str = r#"class Collection:
    def add(self, x):
        return x
"#;

const USE: &str = r#"from models import Collection


def use(flag):
    coll = None
    if flag:
        coll = Collection()
    else:
        coll = Collection()
    coll.add(1)
"#;

/// Without a second class of the method name.
#[test]
#[allow(non_snake_case)]
fn a_rebound_variable_is_linked_without_a_namesake__slow() {
    let (_tmp, root) = indexed(&[("models.py", ONE), ("app.py", USE)]);
    assert_eq!(links(&root), ["app.py:use -> models.py:Collection.add"]);
}
