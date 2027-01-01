//! 0902: a call of a Python class is linked to the `__new__` it runs and to the
//! written `__init__` of a decorated class. An enum is not linked to either, and
//! an imported class without a constructor stays itself.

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

/// `file:caller -> file:callee` of every link.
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
             JOIN project_files g ON g.id = c.file_id",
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

const MODELS: &str = "from dataclasses import dataclass\n\
     from enum import Enum\n\
     \n\
     @dataclass\n\
     class Own:\n\
     \x20   a: int\n\
     \x20   def __init__(self):\n\
     \x20       self.a = 1\n\
     \n\
     class Plain:\n\
     \x20   def __init__(self):\n\
     \x20       pass\n\
     \n\
     @dataclass\n\
     class Made(Plain):\n\
     \x20   a: int = 0\n\
     \n\
     class BelowMade(Made):\n\
     \x20   pass\n\
     \n\
     class New:\n\
     \x20   def __new__(cls):\n\
     \x20       return object.__new__(cls)\n\
     \n\
     class BelowNew(New):\n\
     \x20   pass\n\
     \n\
     class Calls(New):\n\
     \x20   def __init__(self):\n\
     \x20       super().__init__()\n\
     \n\
     class Both:\n\
     \x20   def __new__(cls):\n\
     \x20       return object.__new__(cls)\n\
     \x20   def __init__(self):\n\
     \x20       pass\n\
     \n\
     class Colour(Enum):\n\
     \x20   RED = 1\n\
     \x20   def __new__(cls, value):\n\
     \x20       return object.__new__(cls)\n\
     \n\
     class Shade(Enum):\n\
     \x20   RED = 1\n\
     \x20   def __init__(self, value):\n\
     \x20       self.v = value\n\
     \n\
     class Toggle(FeatureFlag):\n\
     \x20   def __init__(self):\n\
     \x20       pass\n\
     \n\
     class Shared(Enum):\n\
     \x20   def __init__(self, value):\n\
     \x20       self.v = value\n\
     \n\
     class Perhaps(Plain):\n\
     \x20   if VERSION > 1:\n\
     \x20       def __new__(cls):\n\
     \x20           return object.__new__(cls)\n\
     \n\
     def near():\n\
     \x20   return BelowNew()\n\
     \n\
     def perhaps():\n\
     \x20   return Perhaps()\n";

/// Another class of a name, so that the name alone is not enough.
const TWIN: &str = "class New:\n\
     \x20   def __new__(cls):\n\
     \x20       return object.__new__(cls)\n";

const APP: &str = "from shop.models import Both, BelowMade, BelowNew, Colour, Made, New, Own, Perhaps, Shade, Shared, Toggle\n\
     import shop.models as models\n\
     \n\
     class Far(New):\n\
     \x20   pass\n\
     \n\
     class Tint(Shared):\n\
     \x20   RED = 1\n\
     \x20   def __init__(self, value):\n\
     \x20       super().__init__(value)\n\
     \n\
     def own():\n\
     \x20   return Own()\n\
     \n\
     def made():\n\
     \x20   return Made()\n\
     \n\
     def below_made():\n\
     \x20   return BelowMade()\n\
     \n\
     def new():\n\
     \x20   return New()\n\
     \n\
     def below():\n\
     \x20   return BelowNew()\n\
     \n\
     def far():\n\
     \x20   return Far()\n\
     \n\
     def both():\n\
     \x20   return Both()\n\
     \n\
     def toggle():\n\
     \x20   return Toggle()\n\
     \n\
     def enums():\n\
     \x20   return [Colour(1), Shade(1), Perhaps()]\n\
     \n\
     def through():\n\
     \x20   return models.BelowNew()\n";

fn shop() -> (TempDir, PathBuf) {
    indexed(&[
        ("shop/__init__.py", ""),
        ("shop/models.py", MODELS),
        ("shop/twin.py", TWIN),
        ("app.py", APP),
    ])
}

#[test]
#[allow(non_snake_case)]
fn python_calls_of_a_class_reach_its_constructor__slow() {
    let (_tmp, root) = shop();
    let expected = [
        // `super()` in an enum runs the `__init__` of an imported enum above.
        "app.py:Tint.__init__ -> shop/models.py:Shared.__init__",
        "app.py:below -> shop/models.py:BelowNew",
        "app.py:below_made -> shop/models.py:BelowMade",
        "app.py:both -> shop/models.py:Both.__init__",
        "app.py:far -> shop/models.py:New.__new__",
        "app.py:made -> shop/models.py:Made",
        "app.py:new -> shop/models.py:New.__new__",
        "app.py:own -> shop/models.py:Own.__init__",
        "app.py:through -> shop/models.py:BelowNew",
        "app.py:toggle -> shop/models.py:Toggle.__init__",
        "shop/models.py:near -> shop/models.py:New.__new__",
    ];
    // `super().__init__()` of `Calls` goes to no `__new__`, no call of an enum is
    // linked, and no class whose `__new__` stands in an `if`.
    assert_eq!(links(&root), expected);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), expected);
}

/// The reasons that name a caller.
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

const ORDER: &str = "class Order:\n\
     \x20   def __new__(cls):\n\
     \x20       return object.__new__(cls)\n\
     \n\
     def other():\n\
     \x20   return 1\n";

const USE: &str = "from models import Order\n\
     \n\
     def make():\n\
     \x20   return Order()\n";

#[test]
#[allow(non_snake_case)]
fn a_changed_new_of_python_names_its_caller__slow() {
    let (_tmp, root) = indexed(&[("models.py", ORDER), ("app.py", USE)]);
    write(
        &root,
        "models.py",
        &ORDER.replace("object.__new__(cls)", "None"),
    );
    let found = named(&root);
    assert!(
        found
            .iter()
            .any(|reason| reason.contains("make calls __new__")),
        "{found:?}"
    );
}

#[test]
#[allow(non_snake_case)]
fn a_removed_python_class_with_new_is_told_once__slow() {
    let (_tmp, root) = indexed(&[("models.py", ORDER), ("app.py", USE)]);
    write(&root, "models.py", "def other():\n    return 1\n");
    let found = named(&root);
    assert_eq!(found, ["Structurally coupled: make makes Order"]);
}
