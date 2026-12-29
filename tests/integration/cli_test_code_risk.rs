//! 0824: what a change edits in a test is low. A test helper with a new
//! signature that another test still calls is medium, and so is one whose users
//! were not looked for.

use crate::common::{git_add_and_commit, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::{TempDir, tempdir};

const VIEWS: &str = "def total(items):\n    return sum(items)\n";
const TEST_VIEWS: &str = "from views import total\n\n\n\
                          def helper_unused(value):\n    return value + 1\n\n\n\
                          def test_total():\n    assert total([1]) == 1\n";
const TEST_HELPERS: &str = "def make_cart(size):\n    return [1] * size\n\n\n\
                            def lonely(a):\n    return a\n";
const TEST_CART: &str = "from test_helpers import make_cart\n\n\n\
                         def test_cart():\n    assert make_cart(2) == [1, 1]\n";
const CONFTEST: &str = "import pytest\n\n\n@pytest.fixture\ndef basket():\n    return [1]\n";
const TEST_BASKET: &str = "def test_basket(basket):\n    assert basket\n";
const FILES: [(&str, &str); 6] = [
    ("views.py", VIEWS),
    ("test_views.py", TEST_VIEWS),
    ("test_helpers.py", TEST_HELPERS),
    ("test_cart.py", TEST_CART),
    ("conftest.py", CONFTEST),
    ("test_basket.py", TEST_BASKET),
];

fn write(root: &Path, path: &str, content: &str) {
    fs::write(root.join(path), content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

/// A project with the files committed, and indexed when `index`.
fn project(index: bool) -> TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join(".git/info")).unwrap();
    write(root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in FILES {
        write(root, path, content);
    }
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    if index {
        ledgerful(root, &["index"]);
    }
    tmp
}

/// Edit one file, check the level and the first line, and put it back.
fn check(root: &Path, path: &str, content: &str, level: &str, line: &str) {
    write(root, path, content);
    let report: Value = serde_json::from_str(&ledgerful(
        root,
        &["change-context", "--json", "--detail", "standard"],
    ))
    .unwrap();
    assert_eq!(report["riskLevel"], level, "{path}: {report:#}");
    let told = report["agentSummary"]["riskOneLiner"].as_str();
    assert!(
        told.is_some_and(|told| told.starts_with(line)),
        "{path}: {report:#}"
    );
    for (name, original) in FILES {
        if name == path {
            write(root, path, original);
        }
    }
}

const CALLED: &str = "medium: signature of make_cart changed";

#[test]
#[allow(non_snake_case)]
fn an_edit_of_test_code_is_low_unless_another_test_breaks__slow() {
    let tmp = project(true);
    let root = tmp.path();
    let edited = TEST_VIEWS.replace("value + 1", "value + 2");
    check(root, "test_views.py", &edited, "low", "low:");
    // Its callers were looked for, and there are none.
    let unused = TEST_HELPERS.replace("lonely(a)", "lonely(a, b)");
    check(root, "test_helpers.py", &unused, "low", "low:");
    let called = TEST_HELPERS.replace("make_cart(size)", "make_cart(size, price)");
    let line = format!("{CALLED}, test_cart still calls it");
    check(root, "test_helpers.py", &called, "medium", &line);
    // A test takes the fixture by its name: no call shows it.
    check(root, "conftest.py", "import pytest\n", "medium", "medium:");
    let views = VIEWS.replace("sum(items)", "sum(items, 0)");
    check(root, "views.py", &views, "medium", "medium:");
}

#[test]
#[allow(non_snake_case)]
fn without_a_call_graph_a_new_signature_of_a_helper_is_medium__slow() {
    let tmp = project(false);
    let called = TEST_HELPERS.replace("make_cart(size)", "make_cart(size, price)");
    check(tmp.path(), "test_helpers.py", &called, "medium", CALLED);
}
