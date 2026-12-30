//! 0861: `tests/test_<name>.py` belongs to the only module of that name.

use super::*;

const TEST: &str = "tests/test_cart.py";

fn modified(paths: &[&str]) -> Vec<ChangedFile> {
    paths
        .iter()
        .map(|path| py_change(path, "Modified", None))
        .collect()
}

fn assert_runs(files: &[&str], changes: Vec<ChangedFile>, tests: &str) {
    let plan = python_plan_files(files, changes);
    let planned: Vec<&str> = plan.steps.iter().map(|step| &*step.command).collect();
    assert_eq!(
        planned,
        [format!("python -m pytest {tests}")],
        "{files:?}: {:?}",
        plan.fallback_reason
    );
}

fn assert_refuses(files: &[&str], changes: Vec<ChangedFile>, list: &str, note: &str) {
    let plan = python_plan_files(files, changes);
    let trigger = format!("{}{note}", py_no_test_trigger(list));
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&trigger)),
        "{files:?}"
    );
    assert!(plan.steps.is_empty(), "{files:?}: {:?}", plan.steps);
}

#[test]
fn the_only_module_of_a_name_takes_a_test_with_a_shorter_path() {
    for (source, test) in [
        ("shop/cart.py", TEST),
        ("src/shop/cart.py", TEST),
        ("shop/db/cart.py", "tests/db/test_cart.py"),
        ("shop/db/cart.py", TEST),
        ("shop/db/cart.py", "test/cart_test.py"),
    ] {
        assert_runs(&[source, test], modified(&[source]), test);
    }
}

#[test]
fn the_longest_path_with_a_test_wins_and_todays_rule_comes_first() {
    let source = "shop/db/cart.py";
    assert_runs(
        &[source, "tests/db/test_cart.py", TEST],
        modified(&[source]),
        "tests/db/test_cart.py",
    );
    assert_runs(
        &[source, "other/cart.py", "tests/shop/db/test_cart.py", TEST],
        modified(&[source]),
        "tests/shop/db/test_cart.py",
    );
}

#[test]
fn a_second_module_of_the_name_refuses_and_both_are_named() {
    assert_refuses(
        &["shop/cart.py", "other/cart.py", TEST],
        modified(&["shop/cart.py"]),
        "shop/cart.py",
        "; shop/cart.py and other/cart.py share the name",
    );
    // Letter case is ignored.
    assert_refuses(
        &["shop/cart.py", "other/Cart.py", TEST],
        modified(&["shop/cart.py"]),
        "shop/cart.py",
        "; shop/cart.py and other/Cart.py share the name",
    );
    // A package folder is a module too.
    assert_refuses(
        &["utils/cart.py", "app/cart/__init__.py", TEST],
        modified(&["utils/cart.py"]),
        "utils/cart.py",
        "; utils/cart.py and app/cart/__init__.py share the name",
    );
    // Without a candidate the second module is not the reason.
    assert_refuses(
        &["shop/cart.py", "other/cart.py"],
        modified(&["shop/cart.py"]),
        "shop/cart.py",
        "",
    );
}

#[test]
fn copies_in_skipped_folders_do_not_count() {
    assert_runs(
        &[
            "shop/cart.py",
            "env/pyvenv.cfg",
            "env/lib/cart.py",
            ".venv/lib/cart.py",
            "build/lib/shop/cart.py",
            TEST,
        ],
        modified(&["shop/cart.py"]),
        TEST,
    );
}

#[test]
fn a_deleted_module_of_the_name_counts() {
    let mut changes = modified(&["shop/cart.py"]);
    changes.push(py_change("other/cart.py", "Deleted", None));
    assert_refuses(
        &["shop/cart.py", TEST],
        changes,
        "other/cart.py, shop/cart.py",
        "; other/cart.py and shop/cart.py share the name",
    );
    // Deleted alone, its test still runs.
    assert_runs(
        &[TEST],
        vec![py_change("shop/cart.py", "Deleted", None)],
        TEST,
    );
}

#[test]
fn a_moved_module_is_one_module() {
    assert_runs(
        &["store/cart.py", TEST],
        vec![py_change("store/cart.py", "Renamed", Some("shop/cart.py"))],
        TEST,
    );
    // The old name is looked up by the same rule.
    assert_runs(
        &["shop/basket.py", "shop/test_basket.py", TEST],
        vec![py_change("shop/basket.py", "Renamed", Some("shop/cart.py"))],
        "shop/test_basket.py tests/test_cart.py",
    );
}

#[test]
fn a_changed_init_file_still_refuses() {
    let plan = python_plan_files(
        &["shop/__init__.py", "tests/test___init__.py"],
        modified(&["shop/__init__.py"]),
    );
    assert!(plan.refused, "{:?}", plan.steps);
    let reason = plan.fallback_reason.unwrap_or_default();
    assert!(reason.contains("can affect many tests"), "{reason}");
}

#[test]
fn a_walk_that_reaches_its_limit_knows_no_names() {
    let (_tmp, root) = python_fixture(&["shop/cart.py", TEST]);
    let walk = |max| super::super::python::module_files_within(root.as_std_path(), max);
    assert!(walk(1).is_none());
    let files = walk(100).unwrap_or_default();
    let carts: Vec<&str> = files
        .get("cart.py")
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    assert_eq!(carts, ["shop/cart.py"]);
}
