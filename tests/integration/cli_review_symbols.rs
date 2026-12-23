//! Track 0723: `ledgerful review` compares a range with its base.

use crate::common::{git_add_and_commit, run_cli_isolated, setup_git_repo};
use ledgerful::state::layout::Layout;
use ledgerful::state::storage::StorageManager;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn affected_symbols(root: &Path) -> serde_json::Value {
    let (stdout, stderr, code) = run_cli_isolated(
        root,
        &["review", "HEAD~1..HEAD", "--json", "--timeout", "0"],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["blast"]["status"], "ok", "{json}");
    json["affectedSymbols"].clone()
}

#[test]
fn review_names_only_the_symbols_the_range_changed() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    let before = "pub fn alpha() {}\n\npub fn beta() -> u32 {\n    1\n}\n";
    fs::write(root.join("src/lib.rs"), before).unwrap();
    git_add_and_commit(root, "first");
    let after = before.replace("    1", "    2");
    fs::write(root.join("src/lib.rs"), &after).unwrap();
    git_add_and_commit(root, "edit beta");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    assert_eq!(affected_symbols(root), serde_json::json!(["beta"]));

    // The file on disk is no longer the head of the range: nothing is known.
    fs::write(
        root.join("src/lib.rs"),
        format!("{after}\nfn later() {{}}\n"),
    )
    .unwrap();
    assert_eq!(
        affected_symbols(root),
        serde_json::json!(["alpha", "beta", "later"])
    );
}

#[test]
fn review_keeps_the_names_of_a_file_that_was_not_compared() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    let lib = "pub fn alpha() {}\n\npub fn beta() -> u32 {\n    1\n}\n";
    let other = "pub fn aaa() {}\n\npub fn delta() -> u32 {\n    1\n}\n";
    fs::write(root.join("src/lib.rs"), lib).unwrap();
    fs::write(root.join("src/other.rs"), other).unwrap();
    git_add_and_commit(root, "first");
    let other_after = other.replace("    1", "    2");
    fs::write(root.join("src/lib.rs"), lib.replace("    1", "    2")).unwrap();
    fs::write(root.join("src/other.rs"), &other_after).unwrap();
    git_add_and_commit(root, "edit both");
    fs::write(
        root.join("src/other.rs"),
        format!("{other_after}// draft\n"),
    )
    .unwrap();

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    // The changed name first, then every name of the file edited on disk.
    assert_eq!(
        affected_symbols(root),
        serde_json::json!(["beta", "aaa", "delta"])
    );
}
