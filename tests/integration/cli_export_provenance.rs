use crate::common::{
    git_add_and_commit, isolate_cli_env, isolated_command, setup_git_repo, synthetic_home,
};
use ledgerful::commands::init::execute_init;
use ledgerful::config::model::Config;
use ledgerful::ledger::{Category, CommitRequest, TransactionManager, TransactionRequest};
use ledgerful::state::storage::StorageManager;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;

const FIXTURE_ROOT_ENV: &str = "LEDGERFUL_TEST_PROVENANCE_FIXTURE_ROOT";
const FIXTURE_IDS: &str = ".ledgerful/export-provenance-fixture-ids.json";

fn seed_three_commits(root: &Path) -> [String; 3] {
    // Init discovers cwd, and transaction signing resolves its keys from the
    // process home. Run both in the same fixture-local process.
    let mut child = Command::new(std::env::current_exe().unwrap());
    isolate_cli_env(&mut child, &synthetic_home(root));
    let output = child
        .args([
            "--ignored",
            "--exact",
            "cli_export_provenance::seed_provenance_fixture_child",
        ])
        .current_dir(root)
        .env(FIXTURE_ROOT_ENV, root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "provenance fixture seeding failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&fs::read(root.join(FIXTURE_IDS)).unwrap()).unwrap()
}

#[test]
#[ignore = "isolated fixture seeding subprocess only"]
fn seed_provenance_fixture_child() {
    let Some(expected_root) = std::env::var_os(FIXTURE_ROOT_ENV) else {
        return;
    };
    let root = std::env::current_dir().unwrap();
    assert_eq!(
        fs::canonicalize(&root).unwrap(),
        fs::canonicalize(expected_root).unwrap()
    );
    let ids = seed_three_commits_in_child(&root);
    fs::write(root.join(FIXTURE_IDS), serde_json::to_vec(&ids).unwrap()).unwrap();
}

fn seed_three_commits_in_child(root: &Path) -> [String; 3] {
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();
    fs::write(root.join("src/b.rs"), "fn b() {}").unwrap();
    fs::write(root.join("src/c.rs"), "fn c() {}").unwrap();
    git_add_and_commit(root, "initial");

    execute_init(false, false).unwrap();

    let db_path = root.join(".ledgerful/state/ledger.db");
    let mut storage = StorageManager::init(&db_path).unwrap();
    let mut manager = TransactionManager::new(&mut storage, root.to_path_buf(), Config::default());

    let mut ids = Vec::new();
    for (entity, summary) in [
        ("src/a.rs", "first oldest"),
        ("src/b.rs", "second"),
        ("src/c.rs", "third newest"),
    ] {
        let tx = manager
            .start_change(TransactionRequest {
                category: Category::Feature,
                entity: entity.to_string(),
                ..Default::default()
            })
            .unwrap();
        manager
            .commit_change(
                tx.clone(),
                CommitRequest {
                    summary: summary.to_string(),
                    reason: "provenance paging fixture".to_string(),
                    ..Default::default()
                },
                false,
            )
            .unwrap();
        ids.push(tx);
    }
    [ids[0].clone(), ids[1].clone(), ids[2].clone()]
}

fn run_export(root: &Path, args: &[&str]) -> Output {
    isolated_command(env!("CARGO_BIN_EXE_ledgerful"), &synthetic_home(root))
        .args(["ledger", "export-provenance"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap()
}

#[test]
fn export_provenance_limit_is_bare_array() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let _ids = seed_three_commits(root);

    let output = run_export(root, &["--limit", "2", "--offset", "0"]);
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(value.is_array(), "stdout must stay a bare array: {value}");
    assert_eq!(value.as_array().unwrap().len(), 2);
    assert!(value.as_array().unwrap()[0].get("schemaVersion").is_none());
}

#[test]
fn export_provenance_truncated_stderr() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let _ids = seed_three_commits(root);

    let output = run_export(root, &["--limit", "2"]);
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("truncated: offset=0 limit=2 total="),
        "expected truncated line with offset/limit/total, got {stderr}"
    );
}

#[test]
fn export_provenance_page_is_oldest_first() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let ids = seed_three_commits(root);

    let full = run_export(root, &[]);
    assert!(
        full.status.success(),
        "{:?}",
        String::from_utf8_lossy(&full.stderr)
    );
    let full_json: serde_json::Value = serde_json::from_slice(&full.stdout).unwrap();
    let full_rows = full_json.as_array().expect("full array");
    assert!(full_rows.len() >= 3);

    let page = run_export(root, &["--limit", "2", "--offset", "0"]);
    assert!(page.status.success());
    let page_json: serde_json::Value = serde_json::from_slice(&page.stdout).unwrap();
    let page_rows = page_json.as_array().expect("page array");
    assert_eq!(page_rows.len(), 2);
    assert_eq!(page_rows[0]["tx_id"], full_rows[0]["tx_id"]);
    assert_eq!(page_rows[1]["tx_id"], full_rows[1]["tx_id"]);
    assert_eq!(page_rows[0]["committed_at"], full_rows[0]["committed_at"]);
    assert_ne!(page_rows[0]["tx_id"], ids[2]);

    let offset_page = run_export(root, &["--limit", "1", "--offset", "1"]);
    assert!(
        offset_page.status.success(),
        "{:?}",
        String::from_utf8_lossy(&offset_page.stderr)
    );
    let offset_json: serde_json::Value = serde_json::from_slice(&offset_page.stdout).unwrap();
    let offset_rows = offset_json.as_array().expect("offset page array");
    assert_eq!(offset_rows.len(), 1);
    assert_eq!(offset_rows[0]["tx_id"], full_rows[1]["tx_id"]);
}

#[test]
fn export_provenance_limit_zero_refused() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let _ids = seed_three_commits(root);

    let output = run_export(root, &["--limit", "0"]);
    assert!(!output.status.success(), "limit 0 must refuse");
    assert!(
        output.stdout.is_empty(),
        "stdout must be empty on refuse: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}
