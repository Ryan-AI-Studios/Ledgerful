//! Track 0861: `tests/test_<name>.py` is the test of the only module of that name.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use tempfile::tempdir;

#[test]
#[allow(non_snake_case)]
fn a_test_under_a_root_tests_folder_is_planned__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    fs::create_dir_all(root.join("shop")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    for (path, text) in [
        ("pyproject.toml", "[project]\nname = \"shop\"\n"),
        ("shop/cart.py", "def total():\n    return 1\n"),
        (
            "tests/test_cart.py",
            "from shop.cart import total\n\n\ndef test_total():\n    assert total()\n",
        ),
    ] {
        fs::write(root.join(path), text).unwrap();
    }
    git_add_and_commit(&root, "init");
    fs::write(root.join("shop/cart.py"), "def total():\n    return 2\n").unwrap();

    let (stdout, stderr, code) =
        run_cli_isolated(&root, &["verify", "--scope", "fast", "--dry-run", "--json"]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let json: Value = serde_json::from_str(stdout.trim()).expect("stdout must be pure JSON");
    assert_eq!(
        json["steps"][0]["command"], "python -m pytest tests/test_cart.py",
        "{json}"
    );
}
