//! 0885: each dependent of the read list says why it is there, and changed
//! files cannot use up the room of dependents.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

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

/// A committed project, then a commit of `edits` (`None` removes the file), and
/// an index of the result.
fn changed_project(files: &[(&str, &str)], edits: &[(&str, Option<&str>)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "first");
    for (path, content) in edits {
        match content {
            Some(content) => write(&root, path, content),
            None => fs::remove_file(root.join(path)).unwrap(),
        }
    }
    git_add_and_commit(&root, "change");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index"]);
    (tmp, root)
}

fn context(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec![
        "change-context",
        "--json",
        "--detail",
        "standard",
        "--base-ref",
        "HEAD~1",
    ];
    args.extend(extra);
    serde_json::from_str(ledgerful(root, &args).trim()).unwrap()
}

fn entry<'a>(report: &'a Value, path: &str) -> &'a Value {
    report["readSet"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == path)
        .unwrap_or_else(|| panic!("no {path}: {report:#}"))
}

#[test]
#[allow(non_snake_case)]
fn a_caller_keeps_its_place_and_says_why__slow() {
    let util = "pub fn edited() -> u32 {\n    1\n}\n";
    let (_tmp, root) = changed_project(
        &[
            ("src/lib.rs", "mod a;\nmod b;\nmod user;\nmod util;\n"),
            ("src/util.rs", util),
            ("src/a.rs", "pub fn a() {}\n"),
            ("src/b.rs", "pub fn b() {}\n"),
            (
                "src/user.rs",
                "pub fn first() {}\n\npub fn caller() {\n    crate::util::edited();\n}\n",
            ),
        ],
        &[
            ("src/util.rs", Some(&util.replace("    1", "    3"))),
            ("src/a.rs", Some("pub fn a() {\n    let _ = 1;\n}\n")),
            ("src/b.rs", Some("pub fn b() {\n    let _ = 1;\n}\n")),
        ],
    );

    let report = context(&root, &[]);
    let user = entry(&report, "src/user.rs");
    assert_eq!(user["reason"], "blast", "{report:#}");
    assert_eq!(
        user["why"],
        json!({
            "symbol": "edited",
            "usedBy": "caller",
            "line": 3,
            "link": "RESOLVED",
            "hop": 1,
        }),
        "{report:#}"
    );
    assert!(entry(&report, "src/util.rs").get("why").is_none());

    // Three changed files would fill two places.
    let report = context(&root, &["--max-files", "2"]);
    let reasons: Vec<&str> = report["readSet"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["reason"].as_str())
        .collect();
    assert_eq!(reasons, ["changed", "blast"], "{report:#}");
    assert!(
        report["analysisWarnings"]
            .to_string()
            .contains("2 changed files and 0 dependents left out"),
        "{report:#}"
    );
}

#[test]
#[allow(non_snake_case)]
fn a_test_block_says_which_symbol_it_uses__slow() {
    let price = "export function price(n) {\n  return n;\n}\n";
    let test =
        "import { price } from '../src/price.js';\n\ntest('price', () => {\n  price(1);\n});\n";
    let (_tmp, root) = changed_project(
        &[("src/price.js", price), ("test/price.test.js", test)],
        &[(
            "src/price.js",
            Some(&price.replace("return n", "return n + 1")),
        )],
    );

    let report = context(&root, &[]);
    assert_eq!(
        entry(&report, "test/price.test.js")["why"],
        json!({"symbol": "price", "line": 4, "link": "RESOLVED", "hop": 1}),
        "{report:#}"
    );
}

#[test]
#[allow(non_snake_case)]
fn an_importer_of_what_is_gone_says_what_it_imports__slow() {
    let (_tmp, root) = changed_project(
        &[
            ("a.js", "export const A = 1;\n"),
            ("b.js", "import { A } from './a';\nexport const x = A;\n"),
            ("c.js", "export const LIMIT = 1;\nexport const B = 2;\n"),
            (
                "d.js",
                "import { LIMIT } from './c';\nexport const y = LIMIT;\n",
            ),
        ],
        &[("a.js", None), ("c.js", Some("export const B = 2;\n"))],
    );

    let report = context(&root, &[]);
    let gone_file = entry(&report, "b.js");
    assert_eq!(gone_file["reason"], "gone_import", "{report:#}");
    assert_eq!(gone_file["why"], json!({"written": "./a"}), "{report:#}");
    let gone_name = entry(&report, "d.js");
    assert_eq!(
        gone_name["why"],
        json!({"symbol": "LIMIT", "written": "./c"}),
        "{report:#}"
    );
}
