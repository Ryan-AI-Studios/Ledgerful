//! 0846 and 0856: `node --test` also runs the tests in the matching folder under
//! `test/` or `tests/` and in `__tests__` beside the source. In a file of their own because of the 512 KB rule.

use super::*;

fn planned(files: &[&str], changed: &str, command: &str, count: usize) {
    let (_tmp, root) = node_fixture(files);
    let plan = node_plan(&root, vec![node_change(changed)]);
    assert_node_planned(&plan, command, count, command);
}

fn refused(files: &[&str], changed: &str) {
    let (_tmp, root) = node_fixture(files);
    let plan = node_plan(&root, vec![node_change(changed)]);
    assert_node_refused(&plan, &node_no_test_trigger(changed), &format!("{files:?}"));
}

#[test]
fn node_fast_mirror_folder_leaves_out_one_leading_src_or_lib() {
    for (source, test) in [
        ("a.js", "test/a.test.js"),
        ("lib/a.js", "test/a.test.js"),
        ("src/a.js", "test/a.test.js"),
        ("src/b/a.js", "test/b/a.test.js"),
        ("app/a.js", "test/app/a.test.js"),
        ("lib/src/a.js", "test/src/a.test.js"),
    ] {
        planned(&[source, test], source, &format!("node --test {test}"), 1);
    }
    // Only one `src` or `lib` is left out, and only a leading one.
    refused(&["lib/src/a.js", "test/a.test.js"], "lib/src/a.js");
    refused(&["app/lib/a.js", "test/app/a.test.js"], "app/lib/a.js");
    // The folder is `test`, spelled so.
    refused(&["lib/a.js", "Test/a.test.js"], "lib/a.js");
    // No folder below the mirror folder is searched.
    refused(&["lib/a.js", "test/unit/a.test.js"], "lib/a.js");
}

#[test]
fn node_fast_mirror_folder_takes_every_name_that_node_runs() {
    for name in [
        "a.test.js",
        "a-test.js",
        "a_test.js",
        "test-a.js",
        "a.js",
        "a.spec.js",
        "a.cjs",
        "a.spec.mjs",
    ] {
        let test = format!("test/{name}");
        planned(
            &["lib/a.js", &test],
            "lib/a.js",
            &format!("node --test {test}"),
            1,
        );
    }
    for name in ["b.js", "a.tests.js", "A.js", "a.ts", "a.helper.js"] {
        refused(&["lib/a.js", &format!("test/{name}")], "lib/a.js");
    }
    // Beside the source Node runs neither of them.
    for beside in ["lib/a.spec.js", "lib/a.cjs"] {
        refused(&["lib/a.js", beside], "lib/a.js");
    }
}

#[test]
fn node_fast_mirror_and_sibling_tests_all_run() {
    planned(
        &["lib/a.js", "lib/a.test.js", "test/a.js", "test/a.spec.js"],
        "lib/a.js",
        "node --test lib/a.test.js test/a.js test/a.spec.js",
        3,
    );
    // A changed test below `test/` runs once.
    let (_tmp, root) = node_fixture(&["lib/a.js", "test/a.js"]);
    let plan = node_plan(
        &root,
        vec![node_change("lib/a.js"), node_change("test/a.js")],
    );
    assert_node_planned(&plan, "node --test test/a.js", 1, "once");
}

#[test]
fn node_fast_mirror_folder_of_a_nested_package_counts_as_none() {
    refused(
        &["lib/a.js", "test/package.json", "test/a.test.js"],
        "lib/a.js",
    );
    planned(
        &[
            "lib/a.js",
            "lib/a.test.js",
            "test/package.json",
            "test/a.test.js",
        ],
        "lib/a.js",
        "node --test lib/a.test.js",
        1,
    );
}

#[test]
#[cfg(unix)]
fn node_fast_refuses_a_mirror_folder_it_cannot_list() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, root) = node_fixture(&["lib/a.js", "lib/a.test.js", "test/a.test.js"]);
    let mirror = root.as_std_path().join("test");
    let set = |mode| fs::set_permissions(&mirror, fs::Permissions::from_mode(mode)).unwrap();
    set(0o000);
    // A user such as root can list it all the same.
    let listable = fs::read_dir(&mirror).is_ok();
    let plan = node_plan(&root, vec![node_change("lib/a.js")]);
    set(0o755);
    if !listable {
        assert_node_refused(
            &plan,
            "matching test folder(s) that could not be listed: ./test",
            "unlistable",
        );
    }
}

#[test]
fn node_fast_finds_tests_in_tests_and_dunder_tests_folders() {
    for (source, test) in [
        ("src/cart.js", "tests/cart.test.js"),
        ("lib/cart.js", "tests/cart-test.js"),
        ("cart.js", "tests/cart_test.mjs"),
        ("app/cart.js", "tests/app/test-cart.cjs"),
        ("src/a/b.js", "tests/a/b.test.js"),
        ("src/cart.js", "src/__tests__/cart.test.js"),
        ("cart.js", "__tests__/cart.test.js"),
        ("src/a/b.js", "src/a/__tests__/b-test.js"),
    ] {
        planned(&[source, test], source, &format!("node --test {test}"), 1);
    }
    // No mirror below a root `__tests__`, and only the spelling on disk.
    refused(&["src/a.js", "__tests__/a.test.js"], "src/a.js");
    refused(&["src/a.js", "Tests/a.test.js"], "src/a.js");
    refused(&["src/a.js", "src/__Tests__/a.test.js"], "src/a.js");
}

#[test]
fn node_fast_tests_folders_take_only_names_that_node_runs_by_name() {
    for name in ["a.js", "a.spec.js", "a.spec.mjs"] {
        for folder in ["tests", "src/__tests__"] {
            let other = format!("{folder}/{name}");
            refused(&["src/a.js", &other], "src/a.js");
            let test = format!("{folder}/a.test.js");
            planned(
                &["src/a.js", &other, &test],
                "src/a.js",
                &format!("node --test {test}"),
                1,
            );
        }
    }
}

#[test]
fn node_fast_runs_the_tests_of_every_folder() {
    planned(
        &[
            "src/a.js",
            "src/a.test.js",
            "src/__tests__/a.test.js",
            "test/a.js",
            "tests/a.test.js",
        ],
        "src/a.js",
        "node --test src/__tests__/a.test.js src/a.test.js test/a.js tests/a.test.js",
        4,
    );
    // Two sources that share the mirror folders each get their own `__tests__`.
    let (_tmp, root) = node_fixture(&[
        "lib/a.js",
        "src/a.js",
        "tests/a.test.js",
        "src/__tests__/a.test.js",
    ]);
    let plan = node_plan(
        &root,
        vec![node_change("lib/a.js"), node_change("src/a.js")],
    );
    assert_node_planned(
        &plan,
        "node --test src/__tests__/a.test.js tests/a.test.js",
        2,
        "two sources",
    );
}

#[test]
fn node_fast_helper_inside_a_tests_folder_is_looked_up_beside_it() {
    for helper in ["tests/helper.js", "src/__tests__/helper.js"] {
        refused(&[helper], helper);
    }
    planned(
        &["tests/helper.js", "tests/helper.test.js"],
        "tests/helper.js",
        "node --test tests/helper.test.js",
        1,
    );
    // No `tests/tests` mirror and no `__tests__` inside `__tests__`.
    refused(
        &["tests/helper.js", "tests/tests/helper.test.js"],
        "tests/helper.js",
    );
    refused(
        &[
            "src/__tests__/helper.js",
            "src/__tests__/__tests__/helper.test.js",
        ],
        "src/__tests__/helper.js",
    );
}

#[test]
fn node_fast_tests_folder_of_a_nested_package_counts_as_none() {
    for folder in ["tests", "src/__tests__"] {
        let manifest = format!("{folder}/package.json");
        let test = format!("{folder}/a.test.js");
        refused(&["src/a.js", &manifest, &test], "src/a.js");
        planned(
            &["src/a.js", "src/a.test.js", &manifest, &test],
            "src/a.js",
            "node --test src/a.test.js",
            1,
        );
    }
}

#[test]
#[cfg(unix)]
fn node_fast_refuses_a_tests_folder_it_cannot_list() {
    use std::os::unix::fs::PermissionsExt;
    for folder in ["tests", "src/__tests__"] {
        let test = format!("{folder}/a.test.js");
        let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js", &test]);
        let locked = root.as_std_path().join(folder);
        let set = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
        set(0o000);
        // A user such as root can list it all the same.
        let listable = fs::read_dir(&locked).is_ok();
        let plan = node_plan(&root, vec![node_change("src/a.js")]);
        set(0o755);
        if !listable {
            assert_node_refused(
                &plan,
                &format!("matching test folder(s) that could not be listed: ./{folder}"),
                folder,
            );
        }
    }
}
