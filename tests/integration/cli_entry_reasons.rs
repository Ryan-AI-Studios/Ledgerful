//! 0875: an entry point or handler is named as such, and `scan --impact` as text
//! gives the reasons of the report.

use std::fs;
use std::path::Path;

use tempfile::tempdir;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};

const RUST: &str = "fn main() {\n    println!(\"1\");\n}\n";
const PYTHON: &str =
    "@app.get('/u')\ndef users():\n    return 1\n\n\ndef helper():\n    return 1\n";
const SCRIPT: &str = "export function getUser(req, res) {\n  return 1;\n}\n\
                      export function format() {\n  return 1;\n}\napp.get('/u', getUser);\n";
const GO: &str = "package main\n\nfunc main() {\n\tprintln(1)\n}\n";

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

#[test]
#[allow(non_snake_case)]
fn entry_points_and_handlers_show_in_json_and_text__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    let files = [
        ("src/main.rs", RUST),
        ("app/users.py", PYTHON),
        ("web/users.ts", SCRIPT),
        ("cmd/main.go", GO),
    ];
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    for (path, content) in files {
        write(root, path, content);
    }
    git_add_and_commit(root, "initial");
    for (path, content) in files {
        write(root, path, &content.replace('1', "2"));
    }

    let json = ledgerful(root, &["scan", "--impact", "--json"]);
    let report: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
    let reasons: Vec<&str> = report["riskReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r.as_str())
        .collect();
    for expected in [
        "Entry point changed: main in src/main.rs",
        "Entry point changed: main in cmd/main.go",
        "Handler changed: users",
        "Handler changed: getUser",
        // The control: an ordinary function keeps its own reason.
        "Public symbol modified: format",
    ] {
        assert!(reasons.contains(&expected), "{expected}: {reasons:?}");
    }
    for twice in [
        "Public symbol modified: users",
        "Public symbol modified: getUser",
        "Handler changed: format",
    ] {
        assert!(!reasons.contains(&twice), "{twice}: {reasons:?}");
    }

    // The text lists them in the order of the JSON.
    let text = ledgerful(root, &["scan", "--impact"]);
    let listed: Vec<&str> = text
        .lines()
        .skip_while(|line| line.trim() != "Risk reasons:")
        .skip(1)
        .map_while(|line| line.trim().strip_prefix("- "))
        .collect();
    assert!(!listed.is_empty(), "{text}");
    assert_eq!(listed, reasons[..listed.len()], "{text}");
}

/// The text cuts a long list and counts the rest; `--full` prints it whole.
#[test]
#[allow(non_snake_case)]
fn full_lists_every_reason__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    let functions = |value: u32| -> String {
        (0..12)
            .map(|n| format!("pub fn f{n:02}() -> u32 {{\n    {value}\n}}\n"))
            .collect()
    };
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "src/lib.rs", &functions(1));
    git_add_and_commit(root, "initial");
    write(root, "src/lib.rs", &functions(2));

    let count = |text: &str| text.matches("- Public symbol modified: f").count();
    let short = ledgerful(root, &["scan", "--impact"]);
    assert_eq!(count(&short), 8, "{short}");
    assert!(short.contains("and 4 more (--json lists all)"), "{short}");
    let full = ledgerful(root, &["scan", "--impact", "--full"]);
    assert_eq!(count(&full), 12, "{full}");
    assert!(!full.contains("more (--json lists all)"), "{full}");
}
