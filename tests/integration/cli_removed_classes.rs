//! 0901: calls that still make an object of a removed class are listed, as calls
//! of a removed function are, whether the index is from before or after the edit.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

/// `Order` has no constructor and `Built` has one. `Solo` is made in its own file
/// only. `helper` is the removed function to compare with. `shop/other.py` and
/// `src/other.ts` have an `Order` of their own.
const BEFORE: &[(&str, &str)] = &[
    ("shop/__init__.py", ""),
    (
        "shop/models.py",
        "class Order:\n    total: int = 0\n\n\nclass Built:\n    def __init__(self):\n        pass\n\n\n\
         class Solo:\n    pass\n\n\ndef helper():\n    pass\n\n\ndef same():\n    return Solo()\n",
    ),
    (
        "shop/a.py",
        "from shop.models import Built, Order, helper\n\n\n\
         def by_name():\n    helper()\n    Built()\n    return Order()\n",
    ),
    (
        "shop/b.py",
        "import shop.models as m\n\n\ndef by_module():\n    m.Built()\n    return m.Order()\n",
    ),
    (
        "shop/c.py",
        "from shop import models\n\n\ndef by_package():\n    return models.Order()\n",
    ),
    (
        "shop/other.py",
        "class Order:\n    pass\n\n\ndef own():\n    return Order()\n",
    ),
    (
        "shop/far.py",
        "from shop.other import Order\n\n\ndef far():\n    return Order()\n",
    ),
    (
        "src/models.ts",
        "export class Order {\n  total = 0;\n}\nexport class Built {\n  constructor() {}\n}\n\
         export class Solo {}\nexport function helper() {}\n\
         export function sameTs() {\n  return new Solo();\n}\n",
    ),
    (
        "src/a.ts",
        "import { Built, Order, helper } from './models';\n\
         export function byName() {\n  helper();\n  new Built();\n  return new Order();\n}\n",
    ),
    (
        "src/b.ts",
        "import * as m from './models';\n\
         export function byModule() {\n  new m.Built();\n  return new m.Order();\n}\n",
    ),
    (
        "src/other.ts",
        "export class Order {}\nexport function ownTs() {\n  return new Order();\n}\n",
    ),
    (
        "src/far.ts",
        "import { Order } from './other';\nexport function farTs() {\n  return new Order();\n}\n",
    ),
];

const EXPECTED: [&str; 13] = [
    "byModule -> Built",
    "byModule -> Order",
    "byName -> Built",
    "byName -> Order",
    "byName -> helper",
    "by_module -> Built",
    "by_module -> Order",
    "by_name -> Built",
    "by_name -> Order",
    "by_name -> helper",
    "by_package -> Order",
    "same -> Solo",
    "sameTs -> Solo",
];

/// The classes and `helper` go; who made them stays.
fn edit(root: &Path) {
    write(root, "shop/models.py", "def same():\n    return Solo()\n");
    write(
        root,
        "src/models.ts",
        "export function sameTs() {\n  return new Solo();\n}\n",
    );
}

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

fn json(root: &Path, args: &[&str]) -> Value {
    serde_json::from_str(ledgerful(root, args).trim()).unwrap()
}

fn committed(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "base");
    ledgerful(&root, &["init"]);
    (tmp, root)
}

/// `caller -> removed class or function`, sorted.
fn removed_calls(root: &Path) -> Vec<String> {
    let packet = json(root, &["scan", "--impact", "--json"]);
    let mut calls: Vec<String> = packet["blastRadius"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| {
            edge["evidence"]
                .as_str()
                .is_some_and(|e| e.starts_with("target_removed:"))
        })
        .map(|edge| {
            format!(
                "{} -> {}",
                edge["fromSymbol"].as_str().unwrap(),
                edge["toSymbol"].as_str().unwrap()
            )
        })
        .collect();
    calls.sort();
    calls
}

/// The reasons that name a caller.
fn coupled(root: &Path) -> Vec<String> {
    let packet = json(root, &["change-context", "--json", "--detail", "standard"]);
    let mut found: Vec<String> = packet["riskReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|reason| reason.starts_with("Structurally coupled: "))
        .map(str::to_string)
        .collect();
    found.sort();
    found
}

#[test]
#[allow(non_snake_case)]
fn who_makes_a_removed_class_is_listed_with_an_old_and_a_new_index__slow() {
    let (_tmp, root) = committed(BEFORE);
    ledgerful(&root, &["index", "--analyze-graph"]);
    edit(&root);

    assert_eq!(removed_calls(&root), EXPECTED);
    ledgerful(&root, &["index", "--analyze-graph"]);
    assert_eq!(removed_calls(&root), EXPECTED);
}

#[test]
#[allow(non_snake_case)]
fn a_removed_class_is_made_and_a_removed_function_is_called__slow() {
    let (_tmp, root) = committed(&[
        ("shop/__init__.py", ""),
        (
            "shop/models.py",
            "class Order:\n    def __init__(self):\n        pass\n\n\ndef helper():\n    pass\n",
        ),
        (
            "shop/b.py",
            "import shop.models as m\n\n\ndef by_module():\n    return m.Order()\n",
        ),
        (
            "shop/c.py",
            "from shop import models\n\n\ndef runs():\n    models.helper()\n",
        ),
    ]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    write(&root, "shop/models.py", "KEPT = 1\n");
    let expected = [
        "Structurally coupled: by_module makes Order",
        "Structurally coupled: runs calls helper",
    ];

    assert_eq!(coupled(&root), expected);
    ledgerful(&root, &["index", "--analyze-graph"]);
    assert_eq!(coupled(&root), expected);
}

#[test]
#[allow(non_snake_case)]
fn a_moved_class_is_listed_where_the_old_place_is_named__slow() {
    let (_tmp, root) = committed(&[
        ("shop/__init__.py", ""),
        ("shop/models.py", "class Order:\n    pass\n\n\nKEPT = 1\n"),
        (
            "shop/b.py",
            "import shop.models as m\n\n\ndef by_module():\n    return m.Order()\n",
        ),
    ]);
    write(&root, "shop/models.py", "KEPT = 1\n");
    write(&root, "shop/store.py", "class Order:\n    pass\n");
    // So that the new file counts.
    git_add_and_commit(&root, "move");
    ledgerful(&root, &["index", "--analyze-graph"]);

    let packet = json(&root, &["change-context", "--json", "--base-ref", "HEAD~1"]);
    let reasons = packet["riskReasons"].to_string();
    assert!(
        reasons.contains("Structurally coupled: by_module makes Order"),
        "{packet}"
    );
}
