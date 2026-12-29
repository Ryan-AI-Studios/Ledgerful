//! 0833 and 0835: a test that the index cannot name, such as a callback, a
//! method of a `unittest` class or a Go test, counts as a test of what it uses
//! and of its file.

use crate::common::{
    git_add_and_commit, git_add_and_commit_if_dirty, git_cmd, nested_repo_root, run_cli_isolated,
    setup_git_repo,
};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const SOURCE: &str = "export function f(a: number) {\n  return a + 1;\n}\n";
const EDITED: &str = "export function f(a: number) {\n  return a + 2;\n}\n";

const PLAIN: &str =
    "import { f } from \"../src/a\";\ntest(\"f\", () => {\n  expect(f(1)).toBe(2);\n});\n";
const PLAIN_WITHOUT_F: &str =
    "import { f } from \"../src/a\";\ntest(\"f\", () => {\n  expect(1).toBe(1);\n});\n";

/// The test files that use `f` outside any named function.
const CALLBACK_TESTS: [(&str, &str); 5] = [
    (
        "src/__tests__/under.ts",
        "import { f } from \"../a\";\nit(\"f\", () => {\n  f(1);\n});\n",
    ),
    (
        "tests/described.test.ts",
        "import { f } from \"../src/a\";\ndescribe(\"a\", () => {\n  it(\"f\", () => {\n    f(1);\n  });\n});\n",
    ),
    (
        "tests/handed.test.ts",
        "import { f } from \"../src/a\";\ntest(\"f\", () => {\n  renderHook(f);\n});\n",
    ),
    (
        "tests/node.test.ts",
        "import test from \"node:test\";\nimport { f } from \"../src/a\";\ntest(\"f\", function () {\n  f(1);\n});\n",
    ),
    ("tests/plain.test.ts", PLAIN),
];

/// No test of `f`: a test that only imports it and a script that is no test.
const OTHERS: [(&str, &str); 2] = [
    (
        "tests/imports_only.test.ts",
        "import { f } from \"../src/a\";\ntest(\"nothing\", () => {});\n",
    ),
    ("scripts/run.ts", "import { f } from \"../src/a\";\nf(1);\n"),
];

const HELPER: &str = "import { f } from \"../src/a\";\nfunction check() {\n  return f(1);\n}\ntest(\"f\", () => {\n  check();\n  f(2);\n});\n";

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn json(root: &Path, args: &[&str]) -> Value {
    let stdout = ledgerful(root, args);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {stdout}"))
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A committed repository of `files`, with a plain index.
fn indexed(root: &Path, files: &[(&str, &str)]) {
    setup_git_repo(root);
    git_cmd(root, &["config", "core.autocrlf", "false"]);
    // The synthetic home of the child processes lives inside the repository.
    fs::write(root.join(".git/info/exclude"), "home/\n").unwrap();
    for (path, text) in files {
        write(root, path, text);
    }
    git_add_and_commit(root, "first");
    ledgerful(root, &["init"]);
    // A hook would bring the index up to date behind the test.
    for hook in ["post-commit", "pre-commit", "commit-msg"] {
        let _ = fs::remove_file(root.join(".git/hooks").join(hook));
    }
    git_add_and_commit_if_dirty(root, "init");
    ledgerful(root, &["index"]);
}

/// `(test, kind)` of every mapping of `tests -e`, sorted.
fn mappings(root: &Path, entity: &str) -> Vec<(String, String)> {
    let output = json(root, &["tests", "-e", entity, "--json"]);
    let mut found: Vec<(String, String)> = output["mappings"]
        .as_array()
        .unwrap_or_else(|| panic!("{output}"))
        .iter()
        .map(|item| {
            let kind = item["kind"].as_str().unwrap().to_string();
            if kind == "FILE_USE" {
                assert!(item["selector"].is_null(), "{item}");
                assert!(item["location"]["symbol"].is_null(), "{item}");
            }
            (item["test"].as_str().unwrap().to_string(), kind)
        })
        .collect();
    found.sort();
    found
}

fn file_uses_of(tests: &[&str]) -> Vec<(String, String)> {
    tests
        .iter()
        .map(|test| (test.to_string(), "FILE_USE".to_string()))
        .collect()
}

fn coverage(root: &Path) -> Value {
    let context = json(
        root,
        &[
            "change-context",
            "--json",
            "--detail",
            "standard",
            "--timeout",
            "0",
        ],
    );
    context["testCoverage"].clone()
}

#[test]
#[allow(non_snake_case)]
fn a_test_callback_counts_as_a_test__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    let mut files = vec![("src/a.ts", SOURCE)];
    files.extend(CALLBACK_TESTS);
    files.extend(OTHERS);
    indexed(root, &files);

    let tests: Vec<&str> = CALLBACK_TESTS.iter().map(|(path, _)| *path).collect();
    for entity in ["src/a.ts", "f"] {
        assert_eq!(mappings(root, entity), file_uses_of(&tests), "{entity}");
        let text = ledgerful(root, &["tests", "-e", entity]);
        assert!(text.contains("tests/plain.test.ts (FILE_USE)"), "{text}");
        assert!(!text.contains("imports_only"), "{text}");
        assert!(!text.contains("scripts/run.ts"), "{text}");
    }
    let check = ledgerful(root, &["index", "--check", "--json"]);
    assert!(!check.contains("0 mappings registered"), "{check}");

    write(root, "src/a.ts", EDITED);
    let gaps = coverage(root);
    assert_eq!(gaps["status"], "available", "{gaps}");
    assert_eq!(gaps["mappedCount"], 1, "{gaps}");
    assert_eq!(gaps["unmappedCount"], 0, "{gaps}");

    ledgerful(root, &["scan", "--impact"]);
    let report = fs::read_to_string(root.join(".ledgerful/reports/latest-impact.json")).unwrap();
    let report: Value = serde_json::from_str(&report).unwrap();
    let hints: Vec<&str> = report["blastRadius"]["testHints"]
        .as_array()
        .unwrap_or_else(|| panic!("{report}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(hints, tests, "{report}");
    let covering = &report["testCoverage"][0]["coveringTests"];
    assert_eq!(covering.as_array().map(Vec::len), Some(5), "{report}");
    assert_eq!(covering[0]["mappingKind"], "FILE_USE", "{report}");
    assert!(covering[0]["testSymbol"].is_null(), "{report}");
    git_cmd(root, &["checkout", "-q", "--", "src/a.ts"]);

    // A named helper gives one entry, and it names the helper.
    write(root, "tests/helper.test.ts", HELPER);
    ledgerful(root, &["index", "--incremental"]);
    let found = mappings(root, "f");
    let helper: Vec<&(String, String)> = found
        .iter()
        .filter(|(test, _)| test.starts_with("tests/helper.test.ts"))
        .collect();
    assert_eq!(helper.len(), 1, "{found:?}");
    assert_eq!(helper[0].0, "tests/helper.test.ts::check", "{found:?}");
    assert_ne!(helper[0].1, "FILE_USE", "{found:?}");
    assert_eq!(found.len(), tests.len() + 1, "{found:?}");

    // A test that no longer uses `f` is no test of it.
    write(root, "tests/plain.test.ts", PLAIN_WITHOUT_F);
    ledgerful(root, &["index", "--incremental"]);
    let found = mappings(root, "f");
    assert!(
        !found.iter().any(|(test, _)| test == "tests/plain.test.ts"),
        "{found:?}"
    );
    assert_eq!(found.len(), tests.len(), "{found:?}");
}

#[test]
#[allow(non_snake_case)]
fn a_repository_without_tests_has_no_links__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    indexed(root, &[("src/a.ts", SOURCE), OTHERS[1]]);

    let output = json(root, &["tests", "-e", "src/a.ts", "--json"]);
    assert_eq!(output["resultCount"], 0, "{output}");
    let message = output["message"].as_str().unwrap_or_default();
    assert!(message.contains("No test mappings"), "{output}");

    write(root, "src/a.ts", EDITED);
    let gaps = coverage(root);
    assert_eq!(gaps["status"], "empty_mapping", "{gaps}");
}

#[test]
#[allow(non_snake_case)]
fn script_links_stay_beside_the_rust_ones__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    indexed(
        root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"mixed\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", "pub fn r() -> i32 {\n    1\n}\n"),
            (
                "tests/r.rs",
                "use mixed::r;\n\n#[test]\nfn r_is_one() {\n    assert_eq!(r(), 1);\n}\n",
            ),
            ("src/a.ts", SOURCE),
            ("tests/plain.test.ts", PLAIN),
        ],
    );

    assert_eq!(
        mappings(root, "src/a.ts"),
        file_uses_of(&["tests/plain.test.ts"])
    );
    let rust = mappings(root, "src/lib.rs");
    assert_eq!(rust.len(), 1, "{rust:?}");
    assert_eq!(rust[0].0, "tests/r.rs::r_is_one", "{rust:?}");
}

const KIT: &str =
    "class Kit:\n    def run(self, a):\n        return a + 1\n\n\ndef f(a):\n    return a + 1\n";
const KIT_EDITED: &str =
    "class Kit:\n    def run(self, a):\n        return a + 1\n\n\ndef f(a):\n    return a + 2\n";
const UNITTEST: &str = "import unittest\nfrom src.kit import f, Kit\n\n\nclass KitTest(unittest.TestCase):\n    def test_f(self):\n        self.assertEqual(f(1), 2)\n\n    def test_run(self):\n        self.assertEqual(Kit().run(1), 2)\n";
const UNITTEST_WITHOUT_F: &str = "import unittest\nfrom src.kit import Kit\n\n\nclass KitTest(unittest.TestCase):\n    def test_run(self):\n        self.assertEqual(Kit().run(1), 2)\n";

const GO: &str = "package kit\n\nfunc F(a int) int {\n\treturn a + 1\n}\n";
const GO_EDITED: &str = "package kit\n\nfunc F(a int) int {\n\treturn a + 2\n}\n";
const GO_TEST: &str = "package kit\n\nimport \"testing\"\n\nfunc TestF(t *testing.T) {\n\tif F(1) != 2 {\n\t\tt.Fail()\n\t}\n}\n";

/// `tests -e` and the test gaps of an edit of `source` agree on `test`.
fn the_test_file_covers(root: &Path, source: &str, function: &str, edited: &str, test: &str) {
    for entity in [source, function] {
        assert_eq!(mappings(root, entity), file_uses_of(&[test]), "{entity}");
    }
    write(root, source, edited);
    let gaps = coverage(root);
    assert_eq!(gaps["status"], "available", "{gaps}");
    assert_eq!(gaps["mappedCount"], 1, "{gaps}");
    assert_eq!(gaps["unmappedCount"], 0, "{gaps}");
}

#[test]
#[allow(non_snake_case)]
fn a_unittest_method_counts_as_a_test__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    indexed(
        root,
        &[("src/kit.py", KIT), ("tests/test_kit.py", UNITTEST)],
    );

    the_test_file_covers(root, "src/kit.py", "f", KIT_EDITED, "tests/test_kit.py");
    assert_eq!(mappings(root, "run"), file_uses_of(&["tests/test_kit.py"]));
    git_cmd(root, &["checkout", "-q", "--", "src/kit.py"]);

    // A test that no longer calls `f` is no test of it.
    write(root, "tests/test_kit.py", UNITTEST_WITHOUT_F);
    ledgerful(root, &["index", "--incremental"]);
    let output = json(root, &["tests", "-e", "f", "--json"]);
    assert_eq!(output["resultCount"], 0, "{output}");
    assert_eq!(mappings(root, "run"), file_uses_of(&["tests/test_kit.py"]));
}

#[test]
#[allow(non_snake_case)]
fn a_go_test_of_its_own_package_counts_as_a_test__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    indexed(
        root,
        &[
            ("go.mod", "module kit\n\ngo 1.23\n"),
            ("kit.go", GO),
            ("kit_test.go", GO_TEST),
        ],
    );

    the_test_file_covers(root, "kit.go", "F", GO_EDITED, "kit_test.go");
}
