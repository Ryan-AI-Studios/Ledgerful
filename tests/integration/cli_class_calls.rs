//! 0850: `Kit.create()` of Python, where `Kit` is surely one class of the
//! project, goes to the method of that class.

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

/// `file:caller -> file:callee` of every link to a method of the classes.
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
         WHERE c.symbol_name IN ('create', 'make', 'setup', 'inherited', 'only')",
    )
}

const KIT: &str = r#"class Kit:
    @classmethod
    def create(cls):
        pass

    @staticmethod
    def make():
        pass

    def setup(self):
        pass
"#;

/// Another class of the name, so that the name alone says nothing.
const SECOND: &str = r#"class Kit:
    def create(self):
        pass


class Lonely:
    def only(self):
        pass
"#;

const OWN: &str = r#"class Base:
    def inherited(self):
        pass


class Kit(Base):
    def create(self):
        pass


def own():
    Kit.create()


def above():
    Kit.inherited()
"#;

const APP: &str = r#"import pkg.kit
import pkg.kit as k
from pkg import Kit as Exported
from pkg import kit
from pkg.kit import Kit


def plain():
    Kit.create()


def static():
    Kit.make()


def method(x):
    Kit.setup(x)


def exported():
    Exported.create()


def whole():
    kit.Kit.create()


def renamed():
    k.Kit.create()


def dotted():
    pkg.kit.Kit.create()


def local():
    from pkg.second import Kit as Second

    Second.create()
"#;

const USER: &str = "from .kit import Kit\n\n\ndef relative():\n    Kit.create()\n";

/// Each call here keeps what it had.
const NOT_SURE: &str = r#"from foreign import Widget
from pkg.aliased import Aliased
from pkg.kit import Kit
from pkg.own import Kit as Own


def inherited():
    Own.inherited()


def parameter(Kit):
    Kit.create()


def missing():
    Kit.only()


def nested():
    Kit.db.create()


def foreign():
    Widget.create()


def aliased():
    Aliased.create()
"#;

const REPLACED: &str = "from pkg.kit import Kit\n\nKit.create = print\n\n\n\
    def replaced():\n    Kit.create()\n";

/// One of the two classes has the method from the class above it only.
const EITHER: &str = r#"try:
    from pkg.kit import Kit
except ImportError:
    from pkg.heir import Kit


def either():
    Kit.create()


def either_object():
    Kit().create()


def either_variable():
    made = Kit()
    made.create()
"#;

const HEIR: &str = "class Above:\n    def create(self):\n        pass\n\n\n\
    class Kit(Above):\n    def other(self):\n        pass\n";

const ALIASED: &str = "class Aliased:\n    create = other.create\n";

#[test]
#[allow(non_snake_case)]
fn a_call_on_a_class_links_its_method__slow() {
    let (_tmp, root) = project(&[
        ("pkg/__init__.py", "from .kit import Kit\n"),
        ("pkg/kit.py", KIT),
        ("pkg/second.py", SECOND),
        ("pkg/own.py", OWN),
        ("pkg/user.py", USER),
        ("pkg/aliased.py", ALIASED),
        ("app.py", APP),
        ("not_sure.py", NOT_SURE),
        ("replaced.py", REPLACED),
        ("either.py", EITHER),
        ("pkg/heir.py", HEIR),
    ]);
    assert_eq!(
        links(&root),
        [
            "app.py:dotted -> pkg/kit.py:Kit.create",
            "app.py:exported -> pkg/kit.py:Kit.create",
            "app.py:local -> pkg/second.py:Kit.create",
            "app.py:method -> pkg/kit.py:Kit.setup",
            "app.py:plain -> pkg/kit.py:Kit.create",
            "app.py:renamed -> pkg/kit.py:Kit.create",
            "app.py:static -> pkg/kit.py:Kit.make",
            "app.py:whole -> pkg/kit.py:Kit.create",
            // From a class above the imported one (0898).
            "not_sure.py:inherited -> pkg/own.py:Base.inherited",
            "pkg/own.py:above -> pkg/own.py:Base.inherited",
            "pkg/own.py:own -> pkg/own.py:Kit.create",
            "pkg/user.py:relative -> pkg/kit.py:Kit.create",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_follows_a_call_on_a_class__slow() {
    let app = "from kit import Kit\n\n\ndef go():\n    Kit.create()\n";
    let without = "class Kit:\n    def stop(self):\n        pass\n";
    let linked = ["app.py:go -> kit.py:Kit.create"];
    let (_tmp, root) = project(&[("kit.py", without), ("app.py", app), ("second.py", SECOND)]);
    assert_eq!(links(&root), Vec::<String>::new());

    for (content, expected) in [(KIT, &linked[..]), (without, &[][..]), (KIT, &linked[..])] {
        write(&root, "kit.py", content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {content}");
    }
}
