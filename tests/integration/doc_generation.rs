use camino::Utf8Path;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

use crate::common::{git_add_and_commit, nested_repo_root, run_cli, setup_git_repo};

fn exported(root: &Path) -> BTreeMap<String, String> {
    fs::read_dir(root.join(".ledgerful").join("docs"))
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                fs::read_to_string(entry.path()).unwrap(),
            )
        })
        .collect()
}

#[test]
#[allow(non_snake_case)]
fn export_docs_writes_the_documents_of_the_index__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    ledgerful::state::layout::Layout::new(Utf8Path::from_path(root).unwrap())
        .ensure_state_dir()
        .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "mod other;\nmod util;\n").unwrap();
    fs::write(root.join("src/util.rs"), "pub fn helper() {}\n").unwrap();
    fs::write(
        root.join("src/other.rs"),
        "pub fn caller() {\n    crate::util::helper();\n}\n",
    )
    .unwrap();
    git_add_and_commit(root, "initial");

    let (stdout, stderr, code) =
        run_cli(root, &["index", "--export-docs", "--doc-type", "nothing"]);
    assert_ne!(code, 0, "stdout={stdout}; stderr={stderr}");
    assert!(stderr.contains("dependency_graph"), "{stderr}");
    assert!(!stdout.contains("Doc:"), "{stdout}");

    let (stdout, stderr, code) = run_cli(root, &["index", "--full", "--export-docs"]);
    assert_eq!(code, 0, "stdout={stdout}; stderr={stderr}");
    let first = exported(root);
    assert_eq!(
        first.keys().collect::<Vec<_>>(),
        [
            "ci_pipeline_map.md",
            "dependency_graph.md",
            "module_map.md",
            "module_summary.md",
            "symbol_index.md",
        ]
    );
    assert!(
        first["dependency_graph.md"].contains("| src/other.rs | src/util.rs | 1 |"),
        "{}",
        first["dependency_graph.md"]
    );
    assert!(first.values().all(|content| !content.contains("urn:")));

    // Nothing changed, so this run skips the call graph; the bytes stay.
    let (stdout, stderr, code) = run_cli(root, &["index", "--incremental", "--export-docs"]);
    assert_eq!(code, 0, "stdout={stdout}; stderr={stderr}");
    assert_eq!(exported(root), first);
}
