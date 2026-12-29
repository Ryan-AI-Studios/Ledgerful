//! 0846: `node --test` also runs the tests in the matching folder under
//! `test/`. In a file of their own because of the 512 KB rule.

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
    refused(&["lib/a.js", "tests/a.test.js"], "lib/a.js");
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
