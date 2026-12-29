//! 0824: what a change edits in a test is low. A test helper with a new
//! signature that another test still calls is medium.

use crate::common::{git_add_and_commit, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const VIEWS: &str = "def total(items):\n    return sum(items)\n";
const TEST_VIEWS: &str = "from views import total\n\n\n\
                          def helper_unused(value):\n    return value + 1\n\n\n\
                          def test_total():\n    assert total([1]) == 1\n";
const TEST_HELPERS: &str = "def make_cart(size):\n    return [1] * size\n";
const TEST_CART: &str = "from test_helpers import make_cart\n\n\n\
                         def test_cart():\n    assert make_cart(2) == [1, 1]\n";

fn write(root: &Path, path: &str, content: &str) {
    fs::write(root.join(path), content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

#[test]
#[allow(non_snake_case)]
fn an_edit_of_test_code_is_low_unless_another_test_breaks__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join(".git/info")).unwrap();
    write(root, ".git/info/exclude", "home/\n.ledgerful/\n");
    let files = [
        ("views.py", VIEWS),
        ("test_views.py", TEST_VIEWS),
        ("test_helpers.py", TEST_HELPERS),
        ("test_cart.py", TEST_CART),
    ];
    for (path, content) in files {
        write(root, path, content);
    }
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    let cases = [
        (
            "test_views.py",
            TEST_VIEWS.replace("value + 1", "value + 2"),
            "low",
            "low:",
        ),
        (
            "test_helpers.py",
            "def make_cart(size, price):\n    return [price] * size\n".to_string(),
            "medium",
            "medium: signature of make_cart changed, test_cart still calls it",
        ),
        (
            "views.py",
            VIEWS.replace("sum(items)", "sum(items, 0)"),
            "medium",
            "medium:",
        ),
    ];
    for (path, content, level, line) in cases {
        write(root, path, &content);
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
        let original = files.iter().find(|(name, _)| *name == path);
        if let Some((_, original)) = original {
            write(root, path, original);
        }
    }
}
