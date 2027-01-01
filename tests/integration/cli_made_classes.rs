//! 0899: who makes an object of a class without a constructor is linked to the
//! class itself, and is named when the own part of the class changes.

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

/// The links to a class and to a constructor, and the uses outside functions.
fn links(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut rows = Vec::new();
    for sql in [
        "SELECT f.file_path || ':' || s.qualified_name || ' -> ' || g.file_path || ':' || \
         c.qualified_name FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = s.file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = c.file_id",
        "SELECT f.file_path || ' => ' || g.file_path || ':' || c.qualified_name \
         FROM file_uses u JOIN project_files f ON f.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         JOIN project_files g ON g.id = c.file_id",
    ] {
        let mut statement = conn.prepare(sql).unwrap();
        let found = statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap();
        rows.extend(found.map(Result::unwrap));
    }
    rows.sort();
    rows.dedup();
    rows
}

/// The reasons that name a caller, after an edit of `path`.
fn named(root: &Path) -> Vec<String> {
    let text = ledgerful(root, &["change-context", "--json", "--detail", "standard"]);
    let packet: serde_json::Value = serde_json::from_str(&text).unwrap();
    let reasons = packet["riskReasons"].as_array().unwrap();
    let mut found: Vec<String> = reasons
        .iter()
        .filter_map(|reason| reason.as_str())
        .filter(|reason| reason.starts_with("Structurally coupled: "))
        .map(str::to_string)
        .collect();
    found.sort();
    found
}

const MODELS: &str = "from dataclasses import dataclass\n\
     from outside import Foreign\n\
     \n\
     @dataclass\n\
     class Order:\n\
     \x20   price: int = 1\n\
     \n\
     \x20   def total(self):\n\
     \x20       return 1\n\
     \n\
     class Bad(Exception):\n\
     \x20   pass\n\
     \n\
     class Loose(Foreign):\n\
     \x20   size = 1\n\
     \n\
     class Built:\n\
     \x20   def __init__(self):\n\
     \x20       pass\n\
     \n\
     class Above(Built):\n\
     \x20   size = 1\n\
     \n\
     class New:\n\
     \x20   def __new__(cls):\n\
     \x20       return object.__new__(cls)\n\
     \n\
     class Given:\n\
     \x20   __new__ = make_one\n\
     \n\
     class Meta(metaclass=type):\n\
     \x20   size = 1\n\
     \n\
     @register\n\
     class Wrapped:\n\
     \x20   size = 1\n\
     \n\
     class Twice:\n\
     \x20   size = 1\n\
     \n\
     class Twice:\n\
     \x20   size = 2\n";

/// Another class of each name, so that no name is enough.
const OTHERS: &str = "class Order:\n    pass\n\nclass Bad:\n    pass\n\nclass Loose:\n    pass\n";

const APP: &str = "import shop.models as models\n\
     from shop import Order as Renamed\n\
     from shop.models import (\n\
     \x20   Above, Bad, Built, Given, Loose, Meta, New, Order, Twice, Wrapped\n\
     )\n\
     \n\
     FIRST = Order(1)\n\
     \n\
     class Child(Order):\n\
     \x20   def __init__(self):\n\
     \x20       super().__init__()\n\
     \n\
     class Local(Order):\n\
     \x20   size = 1\n\
     \n\
     def make():\n\
     \x20   return Order(3)\n\
     \n\
     def renamed():\n\
     \x20   return Renamed(3)\n\
     \n\
     def module():\n\
     \x20   return models.Order(3)\n\
     \n\
     def raised():\n\
     \x20   raise Bad('x')\n\
     \n\
     def loose():\n\
     \x20   return Loose()\n\
     \n\
     def local():\n\
     \x20   return Local()\n\
     \n\
     def built():\n\
     \x20   return Built()\n\
     \n\
     def refused():\n\
     \x20   return [Above(), New(), Given(), Meta(), Wrapped(), Twice()]\n\
     \n\
     def parameter(Order):\n\
     \x20   return Order(3)\n\
     \n\
     def only_read(x: Order):\n\
     \x20   return Order\n";

fn python() -> (TempDir, PathBuf) {
    indexed(&[
        ("shop/__init__.py", "from .models import Order\n"),
        ("shop/models.py", MODELS),
        ("shop/others.py", OTHERS),
        ("app.py", APP),
    ])
}

#[test]
#[allow(non_snake_case)]
fn python_objects_of_classes_without_a_constructor__slow() {
    let (_tmp, root) = python();
    assert_eq!(
        links(&root),
        [
            "app.py => shop/models.py:Order",
            "app.py:built -> shop/models.py:Built.__init__",
            "app.py:local -> app.py:Local",
            "app.py:loose -> shop/models.py:Loose",
            "app.py:make -> shop/models.py:Order",
            "app.py:module -> shop/models.py:Order",
            "app.py:raised -> shop/models.py:Bad",
            // `Above` has its constructor from `Built`, which is not followed
            // from another file, and is a class without one. `New` runs its
            // `__new__` (0902).
            "app.py:refused -> shop/models.py:Above",
            "app.py:refused -> shop/models.py:New.__new__",
            "app.py:renamed -> shop/models.py:Order",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn a_call_on_an_object_of_python_is_never_a_plain_function__slow() {
    let (_tmp, root) = indexed(&[
        ("lib.py", "def brought():\n    return 1\n"),
        (
            "app.py",
            "from lib import brought\n\
             \n\
             class Value:\n\
             \x20   field = 1\n\
             \n\
             \x20   def only(self):\n\
             \x20       return 1\n\
             \n\
             def size():\n\
             \x20   return 2\n\
             \n\
             def own():\n\
             \x20   return Value().size()\n\
             \n\
             def imported(make):\n\
             \x20   return make().brought()\n\
             \n\
             def method(make):\n\
             \x20   return make().only()\n\
             \n\
             def plain():\n\
             \x20   return [size(), brought()]\n",
        ),
    ]);
    assert_eq!(
        links(&root),
        [
            // The only method of the name, as before.
            "app.py:method -> app.py:Value.only",
            "app.py:own -> app.py:Value",
            "app.py:plain -> app.py:size",
            "app.py:plain -> lib.py:brought",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn only_the_own_part_of_a_class_names_who_makes_it__slow() {
    let (_tmp, root) = python();
    write(
        &root,
        "shop/models.py",
        &MODELS.replace("return 1", "return 2"),
    );
    assert!(named(&root).is_empty(), "{:?}", named(&root));

    write(
        &root,
        "shop/models.py",
        &MODELS.replace("price: int = 1", "price: int = 2"),
    );
    let found = named(&root);
    assert!(
        !found.is_empty() && found.iter().all(|reason| reason.ends_with(" Order")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|reason| reason.contains(" makes Order")),
        "{found:?}"
    );
}

const KIT: &str = "export class Kit {\n  size = 1;\n  go() {\n    return 1;\n  }\n}\n\
     export class Under extends Kit {\n  width = 1;\n}\n\
     export class Built {\n  constructor() {}\n}\n\
     export default class Main {}\n\
     export declare class Shape {}\n";

const TS_OTHERS: &str = "export class Kit {}\nexport class Under {}\nexport class Main {}\n";

const TS_APP: &str = "import Top, { Built, Kit, Kit as Box, Shape, Under } from './kit';\n\
     import * as ns from './kit';\n\
     class Own {\n  size = 1;\n}\n\
     class Child extends Kit {\n  constructor() {\n    super();\n  }\n}\n\
     class Near extends Built {}\n\
     export const first = new Kit();\n\
     export function make() {\n  return new Kit();\n}\n\
     export function renamed() {\n  return new Box();\n}\n\
     export function module() {\n  return new ns.Kit();\n}\n\
     export function under() {\n  return new Under();\n}\n\
     export function main() {\n  return new Top();\n}\n\
     export function own() {\n  return new Own();\n}\n\
     export function near() {\n  return new Near();\n}\n\
     export function child() {\n  return new Child();\n}\n\
     export function refused() {\n  return new Shape();\n}\n\
     export function parameter(Kit: any) {\n  return new Kit();\n}\n";

const TS_LINKS: [&str; 9] = [
    "src/app.ts => src/kit.ts:Kit",
    "src/app.ts:child -> src/app.ts:Child.constructor",
    "src/app.ts:main -> src/kit.ts:Main",
    "src/app.ts:make -> src/kit.ts:Kit",
    "src/app.ts:module -> src/kit.ts:Kit",
    // The constructor is in the class that the file imports.
    "src/app.ts:near -> src/kit.ts:Built.constructor",
    "src/app.ts:own -> src/app.ts:Own",
    "src/app.ts:renamed -> src/kit.ts:Kit",
    "src/app.ts:under -> src/kit.ts:Under",
];

fn script() -> (TempDir, PathBuf) {
    indexed(&[
        ("package.json", "{\"name\":\"a\",\"version\":\"1.0.0\"}\n"),
        ("src/kit.ts", KIT),
        ("src/others.ts", TS_OTHERS),
        ("src/app.ts", TS_APP),
    ])
}

#[test]
#[allow(non_snake_case)]
fn script_objects_of_classes_without_a_constructor__slow() {
    let (_tmp, root) = script();
    assert_eq!(links(&root), TS_LINKS);
}

#[test]
#[allow(non_snake_case)]
fn an_edit_of_the_class_alone_keeps_and_moves_the_links__slow() {
    let (_tmp, root) = script();
    // Another field: the links find the class again.
    write(
        &root,
        "src/kit.ts",
        &KIT.replace("size = 1", "size = 1;\n  depth = 2"),
    );
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), TS_LINKS);
    // It gets a constructor: the links go there.
    let built = KIT.replace("  size = 1;", "  size = 1;\n  constructor() {}");
    write(&root, "src/kit.ts", &built);
    ledgerful(&root, &["index", "--incremental"]);
    let (_other, fresh) = script();
    write(&fresh, "src/kit.ts", &built);
    ledgerful(&fresh, &["index", "--analyze-graph"]);
    assert_eq!(links(&root), links(&fresh));
    assert!(links(&root).contains(&"src/app.ts:make -> src/kit.ts:Kit.constructor".to_string()));
}
