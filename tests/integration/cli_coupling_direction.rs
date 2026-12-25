//! 0780: a temporal coupling counts for a change of the file whose commits its
//! percentage is about, not for a change of the other file.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn json(root: &Path, args: &[&str]) -> Value {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    serde_json::from_str(stdout.trim()).unwrap()
}

/// Temporal reasons, and files to read because of a coupling.
fn told(root: &Path) -> (Vec<String>, Vec<String>) {
    let report = json(root, &["scan", "--impact", "--json"]);
    let reasons = report["riskReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|reason| reason.starts_with("High temporal coupling"))
        .map(str::to_string)
        .collect();
    let context = json(root, &["change-context", "--json"]);
    let read = context["readSet"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["reason"] == "temporal")
        .map(|entry| entry["path"].as_str().unwrap().to_string())
        .collect();
    (reasons, read)
}

#[test]
fn a_coupling_counts_only_for_the_file_it_is_about() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    // `hub.rs` changes in every commit, `small.rs` in every fourth.
    for n in 0..24 {
        write(&root, "hub.rs", &format!("// hub {n}\n"));
        if n % 4 == 0 {
            write(&root, "small.rs", &format!("// small {n}\n"));
        }
        git_add_and_commit(&root, &format!("change {n}"));
    }
    let (stdout, stderr, code) = run_cli_isolated(&root, &["init"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    write(&root, "hub.rs", "// edited\n");
    assert_eq!(told(&root), (vec![], vec![]), "only the hub is edited");

    write(&root, "hub.rs", "// hub 23\n");
    write(&root, "small.rs", "// edited\n");
    assert_eq!(
        told(&root),
        (
            vec![
                "High temporal coupling: small.rs is usually changed together with hub.rs (100%)"
                    .to_string()
            ],
            vec!["hub.rs".to_string()]
        ),
        "only the small file is edited"
    );
}
