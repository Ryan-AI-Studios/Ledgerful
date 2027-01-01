//! 0906: a method of a Python class with several bases, or with a base written
//! with a dot, is looked up in all classes above it in the order of Python.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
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

/// `file:caller -> file:callee` of every link to one of the methods asked about.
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
             WHERE c.symbol_name IN ('require', 'heartbeat', 'request', 'migrate', 'ping', \
             'close', 'stop', '__token')",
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

/// A class with a method of every name, so that a name alone says nothing.
const OTHER: &str = r#"class Other:
    def require(self):
        pass

    def heartbeat(self):
        pass

    def request(self):
        pass

    def migrate(self):
        pass

    def ping(self):
        pass

    def close(self):
        pass

    def stop(self):
        pass

    def __token(self):
        pass
"#;

const BASE: &str = r#"class Component:
    def require(self):
        pass

    def __token(self):
        pass


class ServerAPI(Component):
    def heartbeat(self):
        pass


class Client(Component):
    def request(self):
        pass
"#;

const ROOT: &str = r#"class Root:
    def migrate(self):
        pass

    def ping(self):
        pass
"#;

const LEFT: &str = r#"from pkg.root import Root


class Left(Root):
    pass
"#;

const RIGHT: &str = r#"from pkg.root import Root


class Right(Root):
    def migrate(self):
        pass
"#;

const SETS: &str = r#"class Sets:
    def setup(self):
        self.require = 1


class Magic:
    def __getattribute__(self, name):
        pass


class Flag:
    request = None
"#;

const API: &str = r#"from pkg.base import Client, ServerAPI


class FastAPI(Client, ServerAPI):
    def go(self):
        self.require()
        self.heartbeat()
        self.request()


def build() -> FastAPI:
    return FastAPI()
"#;

const DIAMOND: &str = r#"from pkg.left import Left
from pkg.right import Right


class Both(Left, Right):
    def go(self):
        self.migrate()
        self.ping()


class Top:
    def close(self):
        pass

    def stop(self):
        pass


class A(Top):
    def ping(self):
        pass


class B(Top):
    def close(self):
        pass


class D(A, B):
    def go(self):
        self.close()
        self.stop()


# Python refuses this order: `Top` stands before its subclass `A`.
class Refused(Top, A):
    def go(self):
        self.ping()
"#;

const DOTTED: &str = r#"import pkg.root as roots
from pkg import base


class Dotted(base.ServerAPI):
    def go(self):
        self.heartbeat()


class Aliased(roots.Root):
    def go(self):
        self.ping()


def dotted():
    Dotted().require()
"#;

const VIEWS: &str = r#"from outside import LoginMixin, View, mix

from pkg.base import Client, ServerAPI
from pkg.base import ServerAPI as Api
from pkg.sets import Flag, Magic, Sets


class Ours:
    def close(self):
        pass


# `LoginMixin` can have `close` itself.
class Mixed(LoginMixin, Ours, View):
    def go(self):
        self.close()


class Open(Ours, ServerAPI, View):
    def go(self):
        self.close()
        self.heartbeat()
        self.require()


class Held(Flag, Client):
    def go(self):
        self.request()


class Later(ServerAPI, Sets):
    def go(self):
        self.require()


class Closed(Magic, ServerAPI):
    def go(self):
        self.heartbeat()


class Unsure(ServerAPI, mix(Ours)):
    def go(self):
        self.require()


# One class under two names, and the method of `Second` before it.
class First(Api):
    pass


class Second(ServerAPI):
    def heartbeat(self):
        pass


class Joined(First, Second):
    def go(self):
        self.heartbeat()
        self.require()
        self.__token()

    def up(self):
        super().heartbeat()
"#;

const APP: &str = r#"from pkg.api import FastAPI, build


def made():
    FastAPI().require()


def held():
    api = FastAPI()
    api.heartbeat()


def typed(api: FastAPI):
    api.request()


def named():
    FastAPI.heartbeat(None)


def returned():
    api = build()
    api.require()


def private():
    FastAPI().__token()
"#;

const LINKS: &[&str] = &[
    "app.py:held -> pkg/base.py:ServerAPI.heartbeat",
    "app.py:made -> pkg/base.py:Component.require",
    "app.py:named -> pkg/base.py:ServerAPI.heartbeat",
    "app.py:returned -> pkg/base.py:Component.require",
    "app.py:typed -> pkg/base.py:Client.request",
    "diamond.py:Both.go -> pkg/right.py:Right.migrate",
    "diamond.py:Both.go -> pkg/root.py:Root.ping",
    "diamond.py:D.go -> diamond.py:B.close",
    "diamond.py:D.go -> diamond.py:Top.stop",
    "dotted.py:Aliased.go -> pkg/root.py:Root.ping",
    "dotted.py:Dotted.go -> pkg/base.py:ServerAPI.heartbeat",
    "dotted.py:dotted -> pkg/base.py:Component.require",
    "pkg/api.py:FastAPI.go -> pkg/base.py:Client.request",
    "pkg/api.py:FastAPI.go -> pkg/base.py:Component.require",
    "pkg/api.py:FastAPI.go -> pkg/base.py:ServerAPI.heartbeat",
    "views.py:Joined.go -> pkg/base.py:Component.require",
    "views.py:Joined.go -> views.py:Second.heartbeat",
    "views.py:Open.go -> pkg/base.py:Component.require",
    "views.py:Open.go -> pkg/base.py:ServerAPI.heartbeat",
    "views.py:Open.go -> views.py:Ours.close",
];

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("pkg/__init__.py", ""),
        ("pkg/base.py", BASE),
        ("pkg/root.py", ROOT),
        ("pkg/left.py", LEFT),
        ("pkg/right.py", RIGHT),
        ("pkg/sets.py", SETS),
        ("pkg/api.py", API),
        ("diamond.py", DIAMOND),
        ("dotted.py", DOTTED),
        ("views.py", VIEWS),
        ("app.py", APP),
    ]
}

fn with_namesakes() -> Vec<(&'static str, &'static str)> {
    let mut files = files();
    files.push(("pkg/other.py", OTHER));
    files
}

#[test]
#[allow(non_snake_case)]
fn a_method_is_looked_up_in_the_order_of_python__slow() {
    let (_tmp, root) = indexed(&with_namesakes());
    assert_eq!(links(&root), LINKS);
    // The marks are not stored.
    let marked: i64 = database(&root)
        .query_row(
            "SELECT COUNT(*) FROM structural_edges WHERE instr(evidence, ' #') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(marked, 0);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);

    // An index of the version before reads the files again and ends the same.
    database(&root)
        .execute_batch(
            "DELETE FROM structural_edges; \
             DELETE FROM file_bindings WHERE bound_name LIKE '#bases:%'; \
             UPDATE index_metadata SET value = '25' WHERE key = 'script_facts'; \
             UPDATE index_metadata SET value = '44' WHERE key = 'call_graph_built';",
        )
        .unwrap();
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);
}

/// `self.name()` never goes by the name alone, so these links stay the same.
#[test]
#[allow(non_snake_case)]
fn the_order_links_the_same_without_a_namesake__slow() {
    let (_tmp, root) = indexed(&files());
    let found = links(&root);
    for link in LINKS {
        assert!(found.contains(&(*link).to_string()), "{link}: {found:#?}");
    }
    let of_self = |link: &&str| link.contains(".go -> ") || link.contains(".up -> ");
    let expected: Vec<&str> = LINKS.iter().copied().filter(of_self).collect();
    let found: Vec<&str> = found.iter().map(String::as_str).filter(of_self).collect();
    assert_eq!(found, expected);
}

/// The calls are in files that no edit touches.
#[test]
#[allow(non_snake_case)]
fn an_edit_of_a_base_alone_moves_the_links__slow() {
    let mut files = with_namesakes();
    let (_tmp, root) = indexed(&files);
    let moved = "from pkg.root import Root\n\n\nclass Right(Root):\n    pass\n";
    write(&root, "pkg/right.py", moved);
    ledgerful(&root, &["index", "--incremental", "--analyze-graph"]);
    let after = links(&root);
    let link = "diamond.py:Both.go -> pkg/root.py:Root.migrate".to_string();
    assert!(after.contains(&link), "{after:#?}");

    for file in &mut files {
        if file.0 == "pkg/right.py" {
            file.1 = moved;
        }
    }
    let (_other, fresh) = indexed(&files);
    assert_eq!(after, links(&fresh));
}

/// `request = None` of an imported base hides the method above it, for
/// `self.request()` as for an object (0908).
#[test]
#[allow(non_snake_case)]
fn a_value_in_an_imported_base_hides_the_method_above__slow() {
    let base = r#"class Root:
    def request(self):
        pass

    def close(self):
        pass


class Valued(Root):
    request = None


class Assigned(Root):
    def setup(self):
        self.request = 1


class Plain(Root):
    other = None
"#;
    let app = r#"from base import Assigned, Plain, Valued


class BelowValued(Valued):
    def go(self):
        self.request()
        self.close()


class BelowAssigned(Assigned):
    def go(self):
        self.request()


class BelowPlain(Plain):
    def go(self):
        self.request()


def objects():
    BelowValued().request()
    BelowPlain().close()
"#;
    let (_tmp, root) = indexed(&[("base.py", base), ("app.py", app), ("pkg/other.py", OTHER)]);
    assert_eq!(
        links(&root),
        [
            "app.py:BelowPlain.go -> base.py:Root.request",
            "app.py:BelowValued.go -> base.py:Root.close",
            "app.py:objects -> base.py:Root.close",
        ]
    );
}
