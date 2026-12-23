//! 0718: changed sources for which no test is known are named.

use super::*;

/// `src/a.rs` is linked to a test, `src/b.rs` is not.
const A: (&str, &str) = ("src/a.rs", "");
const B: (&str, &str) = ("src/b.rs", "");

fn named(plan: &VerificationPlan) -> Vec<String> {
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    changed_sources_without_tests(plan)
}

#[test]
fn a_source_without_a_link_is_named_beside_a_linked_one() {
    assert_eq!(named(&fast_plan_for(&[A, B], &[])), ["src/b.rs"]);
    assert!(named(&fast_plan_for(&[A], &[])).is_empty());
    // A change where no source has a test refuses and names nothing.
    let plan = fast_plan_for(&[B], &[]);
    assert!(plan.refused);
    assert!(changed_sources_without_tests(&plan).is_empty());
}

#[test]
fn a_deleted_source_without_a_link_is_named() {
    for gone in ["src/b.rs", "src/gone.rs"] {
        assert_eq!(named(&fast_plan_for(&[A], &[gone])), [gone]);
    }
}

#[test]
fn a_source_whose_own_tests_run_and_files_that_are_not_code_are_not_named() {
    let inline = "pub fn run() {}\n#[cfg(test)]\nmod tests {\n#[test]\nfn runs() {}\n}\n";
    let plan = fast_plan_for(
        &[
            A,
            ("src/c.rs", inline),
            ("README.md", "text"),
            ("docs/sample.rs", "fn sample() {}\n"),
            ("tests/integration/helper.rs", "fn helper() {}\n"),
        ],
        &[],
    );
    assert!(named(&plan).is_empty());
}

#[test]
fn a_source_whose_changed_test_file_runs_is_not_named() {
    let test = "#[test]\nfn runs() {}\n";
    let module = ("src/c.rs", "#[cfg(test)]\nmod tests;\n");
    for file in ["src/c/tests.rs", "src/c_tests.rs"] {
        let plan = fast_plan_for(&[A, module, (file, test)], &[]);
        assert!(named(&plan).is_empty(), "{file}");
    }
    // The tests of another module, and a test file without a test that runs.
    let ignored = "#[test]\n#[ignore]\nfn waits() {}\n";
    for file in [("src/d/tests.rs", test), ("src/c/tests.rs", ignored)] {
        let plan = fast_plan_for(&[A, module, file], &[]);
        assert_eq!(named(&plan), ["src/c.rs"], "{file:?}");
    }
}

#[test]
fn both_lists_of_a_fast_plan_are_read_apart() {
    let test = "tests/integration/cli_config.rs";
    let files = [
        (
            ".config/nextest.toml",
            "[profile.default]\ndefault-filter = 'not (test(/__slow$/))'\n",
        ),
        (test, "#[test]\nfn a__slow() {}\n"),
        A,
        B,
    ];
    let changes = [test, "src/a.rs", "src/b.rs"]
        .map(|path| ChangedFile {
            path: PathBuf::from(path),
            status: "Modified".to_string(),
            ..Default::default()
        })
        .to_vec();
    let plan = fast_plan_with(&files, changes);
    assert_eq!(named(&plan), ["src/b.rs"]);
    assert_eq!(changed_tests_not_run(&plan), [test]);
}
