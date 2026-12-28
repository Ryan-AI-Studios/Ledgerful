//! 0823: `self.name()`, `cls.name()` and `super().name()` of Python go to the
//! method of the class around, or of the class that it extends.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const BASE: &str = "class Base:\n\
     \x20   def hello(self):\n\
     \x20       pass\n\
     \n\
     \x20   @classmethod\n\
     \x20   def make(cls):\n\
     \x20       pass\n\
     \n\
     \x20   def setup(self):\n\
     \x20       pass\n\
     \n\
     \n\
     class Helper:\n\
     \x20   def assertEqual(self, a, b):\n\
     \x20       pass\n";

const APP: &str = "from unittest import TestCase\n\
     import outside\n\
     from base import Base\n\
     \n\
     \n\
     class Kid(Base):\n\
     \x20   def go(self):\n\
     \x20       self.hello()\n\
     \x20       self.own()\n\
     \n\
     \x20   def own(self):\n\
     \x20       pass\n\
     \n\
     \x20   def start(self):\n\
     \x20       outside.Thread(target=self.own)\n\
     \n\
     \x20   def setup(self):\n\
     \x20       super().setup()\n\
     \n\
     \x20   @classmethod\n\
     \x20   def boot(cls):\n\
     \x20       cls.make()\n\
     \n\
     \n\
     class Top:\n\
     \x20   def up(self):\n\
     \x20       pass\n\
     \n\
     \n\
     class Low(Top):\n\
     \x20   def up(self):\n\
     \x20       super().up()\n\
     \n\
     \n\
     class Odd(outside.Thing):\n\
     \x20   def setup(self):\n\
     \x20       super().setup()\n\
     \n\
     \n\
     class Check(TestCase):\n\
     \x20   def check(self):\n\
     \x20       self.assertEqual(1, 1)\n";

/// Nothing for `Odd.setup` and `Check.check`: their bases are not of the
/// project, and no method is taken by its name.
const LINKS: [&str; 6] = [
    "app.py:Kid.boot -> base.py:Base.make",
    "app.py:Kid.go -> app.py:Kid.own",
    "app.py:Kid.go -> base.py:Base.hello",
    "app.py:Kid.setup -> base.py:Base.setup",
    "app.py:Kid.start -> app.py:Kid.own",
    "app.py:Low.up -> app.py:Top.up",
];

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

/// `file:caller -> file:callee` of every link.
fn links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                || g.file_path || ':' || c.qualified_name \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = e.callee_file_id",
    )
}

#[test]
#[allow(non_snake_case)]
fn self_cls_and_super_go_to_the_method_of_the_class__slow() {
    let (_tmp, root) = project(&[("base.py", BASE), ("app.py", APP)]);
    assert_eq!(links(&root), LINKS);
    // The marks are not stored.
    let marked = "SELECT evidence FROM structural_edges WHERE instr(evidence, ' #') > 0";
    assert_eq!(rows(&root, marked), Vec::<String>::new());

    for (path, content) in [("base.py", BASE), ("app.py", APP)] {
        write(&root, path, &format!("{content}# edited\n"));
    }
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);
}

#[test]
#[allow(non_snake_case)]
fn a_method_that_moves_to_the_base_class_is_linked_there__slow() {
    let call =
        "from base import Base\n\nclass Kid(Base):\n    def go(self):\n        self.hello()\n";
    let own = format!("{call}\n    def hello(self):\n        pass\n");
    let empty = "class Base:\n    pass\n";
    let with = "class Base:\n    def hello(self):\n        pass\n";
    let (_tmp, root) = project(&[("base.py", empty), ("app.py", &own)]);
    assert_eq!(links(&root), ["app.py:Kid.go -> app.py:Kid.hello"]);

    write(&root, "base.py", with);
    write(&root, "app.py", call);
    ledgerful(&root, &["index", "--incremental"]);
    let moved = ["app.py:Kid.go -> base.py:Base.hello"];
    assert_eq!(links(&root), moved);
    ledgerful(&root, &["index", "--analyze-graph"]);
    assert_eq!(links(&root), moved);
}

#[test]
#[allow(non_snake_case)]
fn a_changed_method_names_its_user_in_the_class__slow() {
    let kit = "class Store:\n    def save(self, a):\n        pass\n";
    let app =
        "from kit import Store\n\nclass App(Store):\n    def run(self):\n        self.save(1)\n";
    let (_tmp, root) = project(&[("kit.py", kit), ("app.py", app)]);
    write(&root, "kit.py", &kit.replacen("self, a", "self, a, b", 1));
    let stdout = ledgerful(&root, &["change-context", "--json"]);
    let answer: Value = serde_json::from_str(stdout.trim()).unwrap();
    let line = answer["agentSummary"]["riskOneLiner"].as_str().unwrap();
    assert!(
        line.starts_with("high: signature of save changed, run still calls it"),
        "{line}"
    );
}
