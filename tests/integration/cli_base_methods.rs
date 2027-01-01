//! 0898: a method that a class has from one above it is linked also when the
//! class stands in another file than the call.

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

/// `file:caller -> file:callee` of every link to a method.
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
         WHERE c.symbol_name IN ('run', 'stop', 'only', 'value', '__hidden')",
    )
}

/// Classes with methods of the same names, so that a name alone says nothing.
const PY_OTHER: &str = r#"class Other:
    def run(self):
        pass

    def stop(self):
        pass

    def only(self):
        pass

    def value(self):
        pass

    def __hidden(self):
        pass
"#;

const PY_ROOT: &str = r#"class Root:
    def run(self):
        pass

    def stop(self):
        pass

    def value(self):
        pass

    def __hidden(self):
        pass
"#;

const PY_BASES: &str = r#"from abc import ABC
from typing import Generic, TypeVar

from outside import Foreign
from pkg.other import Other
from pkg.root import Root as Top

T = TypeVar("T")


class Middle(Top):
    def stop(self):
        pass


class Kit(Middle, ABC):
    value = 1


class Box(Middle, Generic[T]):
    def __init__(self):
        self.value = None


class Mixed(Top, Other):
    pass


class Loose(Foreign, Top):
    pass


class Circle(Circle):
    pass
"#;

const PY_APP: &str = r#"from pkg.bases import Box, Circle, Kit, Loose, Middle, Mixed


def made():
    Kit().run()


def held():
    kit = Kit()
    kit.stop()


def typed(kit: Kit):
    kit.run()


def boxed(box: Box[int]):
    box.run()


def named():
    Kit.run(None)


def first_base():
    Mixed().run()


def beside():
    Mixed().only()


def foreign():
    Loose().run()


def class_value():
    Kit().value()


def attribute(box: Box[int]):
    box.value()


def private():
    Kit().__hidden()


def circle():
    Circle().run()


class Own(Middle):
    def go(self):
        self.run()

    def up(self):
        super().run()
"#;

/// `Mixed` is asked before what is above `Middle`, and with it (0906).
const PY_BOTH: &str = r#"from pkg.bases import Middle, Mixed


class Several(Middle, Mixed):
    def go(self):
        self.run()

    def near(self):
        self.stop()


def made_of_both():
    both = Several()
    both.run()
"#;

/// The same where no class of the file can be made by its name alone.
const PY_HIDDEN: &str = r#"from outside import Meta, register
from pkg.bases import Middle, Mixed


@register
class Decorated(Middle, Mixed):
    def go(self):
        self.run()

    def up(self):
        super().run()


class Made(Middle, Mixed, metaclass=Meta):
    def go(self):
        self.run()


def build():
    class Inner(Middle, Mixed):
        def go(self):
            self.run()

    return Inner
"#;

/// An imported base that stands alone, under an unknown decorator.
const PY_ALONE: &str = r#"from outside import register
from pkg.bases import Middle


@register
class Alone(Middle):
    def go(self):
        self.run()
"#;

/// A class of the project with the name of one of Python's own.
const PY_OWN_NAMES: &str = r#"from abc import abstractmethod
from typing import Any

from pkg.other import Other
from pkg.root import Root as Protocol
from pkg.names import Generic


class Kit(Protocol, Other):
    def go(self):
        self.run()


class Plain(Generic):
    def go(self):
        self.stop()
"#;

const PY_NAMES: &str = r#"from pkg.root import Root


class Generic(Root):
    def stop(self):
        pass
"#;

fn python(app: &str) -> Vec<(&'static str, String)> {
    vec![
        ("pkg/__init__.py", String::new()),
        ("pkg/other.py", PY_OTHER.to_string()),
        ("pkg/root.py", PY_ROOT.to_string()),
        ("pkg/bases.py", PY_BASES.to_string()),
        ("app.py", app.to_string()),
        ("both.py", PY_BOTH.to_string()),
        ("hidden.py", PY_HIDDEN.to_string()),
        ("alone.py", PY_ALONE.to_string()),
        ("own_names.py", PY_OWN_NAMES.to_string()),
        ("pkg/names.py", PY_NAMES.to_string()),
    ]
}

fn indexed(files: &[(&str, String)]) -> (TempDir, PathBuf) {
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (*path, content.as_str()))
        .collect();
    project(&files)
}

#[test]
#[allow(non_snake_case)]
fn python_methods_of_imported_bases__slow() {
    let (_tmp, root) = indexed(&python(PY_APP));
    assert_eq!(
        links(&root),
        [
            "alone.py:Alone.go -> pkg/root.py:Root.run",
            "app.py:Own.go -> pkg/root.py:Root.run",
            "app.py:Own.up -> pkg/root.py:Root.run",
            // `class Mixed(Top, Other)`: by the order of Python (0906), not by the
            // name alone (0908).
            "app.py:beside -> pkg/other.py:Other.only",
            "app.py:boxed -> pkg/root.py:Root.run",
            "app.py:first_base -> pkg/root.py:Root.run",
            "app.py:held -> pkg/bases.py:Middle.stop",
            "app.py:made -> pkg/root.py:Root.run",
            "app.py:named -> pkg/root.py:Root.run",
            "app.py:typed -> pkg/root.py:Root.run",
            // 0906: by the order of Python, `Several Middle Mixed Root Other`.
            "both.py:Several.go -> pkg/root.py:Root.run",
            "both.py:Several.near -> pkg/bases.py:Middle.stop",
            "both.py:made_of_both -> pkg/root.py:Root.run",
            "own_names.py:Kit.go -> pkg/root.py:Root.run",
            "own_names.py:Plain.go -> pkg/names.py:Generic.stop",
        ]
    );
}

const TS_OTHER: &str = r#"export class Other {
  run() {}
  stop() {}
  only() {}
  value() {}
}
"#;

const TS_ROOT: &str = r#"export class Root<T> {
  run(x?: T) {}
  stop() {}
  value() {}
  static only() {}
}
export default class Main extends Root<string> {}
"#;

const TS_BASES: &str = r#"import { Foreign } from "outside";
import Main, { Root as Top } from "./root";
export class Middle extends Top<string> {
  stop() {}
}
export class Kit extends Middle {
  constructor(private value: () => void) {
    super();
  }
}
export class Field extends Middle {
  value: () => void;
}
export class Loose extends Foreign {}
export class Late extends Main {}
export class Repo<T> extends Middle {
  save(x: T) {}
}
"#;

const TS_APP: &str = r#"import { Field, Kit, Late, Loose, Middle, Repo } from "./bases";
export function made() {
  new Kit(null).run();
}
export function held() {
  const kit = new Kit(null);
  kit.stop();
}
export function typed(kit: Kit) {
  kit.run();
}
export function generic(repo: Repo<string>) {
  repo.run();
}
export class Service {
  constructor(private repo: Repo<string> | null) {}
  go() {
    this.repo.stop();
  }
}
export function value() {
  new Kit(null).value();
}
export function field(field: Field) {
  field.value();
}
export function foreign() {
  new Loose().run();
}
export function late(late: Late) {
  late.run();
}
export function statics(kit: Kit) {
  kit.only();
}
export function list(kits: Array<Kit>) {
  kits.run();
}
export class Own extends Middle {
  go() {
    this.run();
  }
  up() {
    super.run();
  }
}
class Near extends Middle {}
export function near() {
  new Near().run();
}
"#;

#[test]
#[allow(non_snake_case)]
fn script_methods_of_imported_bases__slow() {
    let (_tmp, root) = project(&[
        ("package.json", "{\"name\":\"a\",\"version\":\"1.0.0\"}\n"),
        ("src/other.ts", TS_OTHER),
        ("src/root.ts", TS_ROOT),
        ("src/bases.ts", TS_BASES),
        ("src/app.ts", TS_APP),
    ]);
    assert_eq!(
        links(&root),
        [
            "src/app.ts:Own.go -> src/root.ts:Root.run",
            "src/app.ts:Own.up -> src/root.ts:Root.run",
            "src/app.ts:Service.go -> src/bases.ts:Middle.stop",
            "src/app.ts:generic -> src/root.ts:Root.run",
            "src/app.ts:held -> src/bases.ts:Middle.stop",
            "src/app.ts:late -> src/root.ts:Root.run",
            "src/app.ts:made -> src/root.ts:Root.run",
            "src/app.ts:near -> src/root.ts:Root.run",
            "src/app.ts:typed -> src/root.ts:Root.run",
        ]
    );
}

/// The calls are in a file that no edit touches.
#[test]
#[allow(non_snake_case)]
fn an_edit_of_a_base_alone_moves_the_links__slow() {
    let mut files = python(PY_APP);
    let (_tmp, root) = indexed(&files);
    let moved = PY_BASES.replace("class Middle(Top):", "class Middle(Other):");
    assert_ne!(moved, PY_BASES);
    write(&root, "pkg/bases.py", &moved);
    ledgerful(&root, &["index", "--incremental", "--analyze-graph"]);
    let after = links(&root);
    assert!(
        after.contains(&"app.py:made -> pkg/other.py:Other.run".to_string()),
        "{after:#?}"
    );

    files[3].1 = moved;
    let (_other, fresh) = indexed(&files);
    assert_eq!(after, links(&fresh));
}
