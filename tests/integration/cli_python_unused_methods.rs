//! 0909: what of Python runs although no link says so is not listed as unused,
//! and what nothing names still is.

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

/// `file:name` of everything that `dead-code` lists.
fn listed(root: &Path) -> Vec<String> {
    let text = ledgerful(root, &["dead-code", "--json", "--threshold", "0.1"]);
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut found: Vec<String> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            let path = finding["filePath"].as_str().unwrap().replace('\\', "/");
            format!("{path}:{}", finding["symbolName"].as_str().unwrap())
        })
        .collect();
    found.sort_unstable();
    found
}

/// A call that links, so that `dead-code` judges Python at all, and the start.
const APP: &str = r#"def _used():
    return 1


def main():
    _used()


if __name__ == "__main__":
    main()
"#;

const OPEN: &str = r#"from outside import make_it


class Kit:
    def _loose(self):
        self._below_loose()

    def _below_loose(self):
        pass

    def _by_body(self):
        pass

    def _never(self):
        self._only_from_never()

    def _only_from_never(self):
        pass


it = make_it()
it._loose()


class Table:
    it._by_body()
"#;

#[test]
#[allow(non_snake_case)]
fn a_call_outside_functions_can_reach_a_method_of_its_name__slow() {
    let (_tmp, root) = indexed(&[("app.py", APP), ("kit.py", OPEN)]);
    assert_eq!(listed(&root), ["kit.py:_never", "kit.py:_only_from_never"]);
}

const SPECIAL: &str = r#"class Kit:
    def __init__(self):
        self._from_init()

    def _from_init(self):
        pass

    def __enter__(self):
        return self

    def __eq__(self, other):
        return True

    def __getattr__(self, name):
        pass

    def __aiter__(self):
        return self

    def __mine__(self):
        pass


def __getattr__(name):
    pass


def __mine_too__(name):
    pass
"#;

#[test]
#[allow(non_snake_case)]
fn a_method_that_python_runs_by_itself_is_not_listed__slow() {
    let (_tmp, root) = indexed(&[("app.py", APP), ("kit.py", SPECIAL)]);
    assert_eq!(listed(&root), ["kit.py:__mine__", "kit.py:__mine_too__"]);
}

const DECORATED: &str = r#"import abc
import functools
from functools import wraps
from overrides import override
from typing import overload

from outside import registry


@registry.add("a")
def _registered():
    _below_registered()


def _below_registered():
    pass


@functools.lru_cache(maxsize=1)
def _cached():
    pass


def _wrapper(function):
    @wraps(function)
    def _inner():
        pass

    return _inner


class Kit:
    @property
    def _size(self):
        return 0

    @override
    def _third_party(self):
        pass

    @staticmethod
    def _static():
        pass

    @classmethod
    def _of_class(cls):
        pass

    @abc.abstractmethod
    def _abstract(self):
        pass

    @overload
    def _overloaded(self):
        pass
"#;

#[test]
#[allow(non_snake_case)]
fn a_function_that_a_decorator_can_keep_is_not_listed__slow() {
    let (_tmp, root) = indexed(&[("app.py", APP), ("kit.py", DECORATED)]);
    assert_eq!(
        listed(&root),
        [
            "kit.py:_abstract",
            "kit.py:_cached",
            "kit.py:_inner",
            "kit.py:_of_class",
            "kit.py:_overloaded",
            "kit.py:_static",
            "kit.py:_wrapper",
        ]
    );
}

const BASE: &str = r#"class Base:
    def _run(self):
        pass

    def _stop(self):
        pass


class Only:
    def _step(self):
        pass


def main():
    Base()._run()


if __name__ == "__main__":
    main()
"#;

const BELOW: &str = r#"from base import Base


class Below(Base):
    def _run(self):
        self._from_run()

    def _from_run(self):
        pass

    def _stop(self):
        pass
"#;

const DEEP: &str = r#"import below


class Deep(below.Below):
    def _run(self):
        pass
"#;

/// A class of no relation, and one that calls the method above its own, which
/// says nothing of a use.
const APART: &str = r#"from base import Only


class Apart:
    def _run(self):
        pass


class Sub(Only):
    def _step(self):
        super()._step()
"#;

fn hierarchy() -> [(&'static str, &'static str); 4] {
    [
        ("base.py", BASE),
        ("below.py", BELOW),
        ("deep.py", DEEP),
        ("apart.py", APART),
    ]
}

/// `Base._run` is called, so `Below._run` and `Deep._run` can run.
const UNUSED_IN_HIERARCHY: [&str; 5] = [
    "apart.py:_run",
    "apart.py:_step",
    "base.py:_step",
    "base.py:_stop",
    "below.py:_stop",
];

#[test]
#[allow(non_snake_case)]
fn a_method_that_overrides_a_used_one_is_not_listed__slow() {
    let (_tmp, root) = indexed(&hierarchy());
    assert_eq!(listed(&root), UNUSED_IN_HIERARCHY);
}

#[test]
#[allow(non_snake_case)]
fn an_index_without_these_facts_is_read_again__slow() {
    let files = [("app.py", APP), ("kit.py", OPEN), ("more.py", DECORATED)];
    let (_tmp, root) = indexed(&files);
    let fresh = listed(&root);
    // As the release before stored them: no row of the calls outside functions
    // and no mark of a decorator.
    database(&root)
        .execute_batch(
            "DELETE FROM file_bindings WHERE bound_name = '#calls'; \
             UPDATE project_symbols SET metadata = json_remove(metadata, '$.kept_by_decorator') \
             WHERE metadata IS NOT NULL; \
             UPDATE index_metadata SET value = '27' WHERE key = 'script_facts'; \
             UPDATE index_metadata SET value = '45' WHERE key = 'call_graph_built';",
        )
        .unwrap();
    assert_ne!(listed(&root), fresh);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(listed(&root), fresh);
}
