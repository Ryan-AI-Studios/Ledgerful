use ledgerful::config::model::Config;
use ledgerful::ledger::*;
use ledgerful::state::storage::StorageManager;
use tempfile::{TempDir, tempdir};

fn setup_storage() -> (TempDir, StorageManager) {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");
    let storage = StorageManager::init(&db_path).unwrap();
    (dir, storage)
}

#[test]
fn test_ledger_start_commit_roundtrip() {
    let (dir, mut storage) = setup_storage();
    let repo_root = dir.path().to_path_buf();

    // Create the file so canonicalize works
    let entity_path = repo_root.join("src/main.rs");
    std::fs::create_dir_all(entity_path.parent().unwrap()).unwrap();
    std::fs::write(&entity_path, "").unwrap();

    let mut tx_mgr = TransactionManager::new(&mut storage, repo_root, Config::default());

    let entity = "src/main.rs";
    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Feature,
            entity: entity.to_string(),
            planned_action: Some("Add new CLI command".to_string()),
            ..Default::default()
        })
        .expect("Should start transaction");

    assert!(!tx_id.is_empty());

    // Verify pending
    let pending = tx_mgr
        .get_pending(entity)
        .expect("Should find pending")
        .expect("Should be Some");
    assert_eq!(pending.tx_id, tx_id);
    assert_eq!(pending.status, "PENDING");

    // Commit
    tx_mgr
        .commit_change(
            tx_id.clone(),
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: "Implemented ledger start command".to_string(),
                reason: "Part of track L1-2".to_string(),
                ..Default::default()
            },
            false,
        )
        .expect("Should commit transaction");

    // Verify committed
    let tx = tx_mgr
        .get_transaction(&tx_id)
        .expect("Should find tx")
        .expect("Should be Some");
    assert_eq!(tx.status, "COMMITTED");

    // Verify ledger entry exists
    let entries = tx_mgr
        .get_ledger_entries_for_tx(&tx_id)
        .expect("Should find entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].summary, "Implemented ledger start command");
}

#[test]
fn test_ledger_start_rollback() {
    let (dir, mut storage) = setup_storage();
    let repo_root = dir.path().to_path_buf();

    let entity_path = repo_root.join("src/lib.rs");
    std::fs::create_dir_all(entity_path.parent().unwrap()).unwrap();
    std::fs::write(&entity_path, "").unwrap();

    let mut tx_mgr = TransactionManager::new(&mut storage, repo_root, Config::default());

    let entity = "src/lib.rs";
    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Bugfix,
            entity: entity.to_string(),
            ..Default::default()
        })
        .unwrap();

    tx_mgr
        .rollback_change(tx_id.clone(), "test rollback".to_string())
        .expect("Should rollback");

    let tx = tx_mgr
        .get_transaction(&tx_id)
        .expect("Should find tx")
        .expect("Should be Some");
    assert_eq!(tx.status, "ROLLED_BACK");

    // Should be able to start a new one for same entity
    let new_tx_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Bugfix,
            entity: entity.to_string(),
            ..Default::default()
        })
        .expect("Should start new transaction after rollback");

    assert_ne!(tx_id, new_tx_id);
}

#[test]
fn test_ledger_conflict() {
    let (dir, mut storage) = setup_storage();
    let repo_root = dir.path().to_path_buf();

    let entity_path = repo_root.join("src/util.rs");
    std::fs::create_dir_all(entity_path.parent().unwrap()).unwrap();
    std::fs::write(&entity_path, "").unwrap();

    let mut tx_mgr = TransactionManager::new(&mut storage, repo_root, Config::default());

    let entity = "src/util.rs";
    tx_mgr
        .start_change(TransactionRequest {
            category: Category::Refactor,
            entity: entity.to_string(),
            ..Default::default()
        })
        .unwrap();

    let result = tx_mgr.start_change(TransactionRequest {
        category: Category::Refactor,
        entity: entity.to_string(),
        ..Default::default()
    });

    match result {
        Err(LedgerError::Conflict(_)) => {}
        _ => panic!("Expected conflict error, got {:?}", result),
    }
}

#[test]
fn test_ledger_atomic() {
    let (dir, mut storage) = setup_storage();
    let repo_root = dir.path().to_path_buf();

    let entity_path = repo_root.join("src/main.rs");
    std::fs::create_dir_all(entity_path.parent().unwrap()).unwrap();
    std::fs::write(&entity_path, "").unwrap();

    let mut tx_mgr = TransactionManager::new(&mut storage, repo_root, Config::default());

    let entity = "src/main.rs";
    tx_mgr
        .atomic_change(
            TransactionRequest {
                category: Category::Docs,
                entity: entity.to_string(),
                ..Default::default()
            },
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: "Update README".to_string(),
                reason: "Documentation".to_string(),
                ..Default::default()
            },
            false,
        )
        .expect("Should perform atomic change");

    let pending = tx_mgr.get_pending(entity).unwrap();
    assert!(pending.is_none());

    let entries = tx_mgr.get_ledger_entries(entity).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].summary, "Update README");
}

#[test]
fn test_fuzzy_matching() {
    let (dir, mut storage) = setup_storage();
    let repo_root = dir.path().to_path_buf();

    let entity_path = repo_root.join("test.txt");
    std::fs::write(&entity_path, "").unwrap();

    let mut tx_mgr = TransactionManager::new(&mut storage, repo_root, Config::default());

    let real_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Feature,
            entity: "test.txt".to_string(),
            ..Default::default()
        })
        .unwrap();

    let prefix = &real_id[..8];
    let matched = tx_mgr.resolve_tx_id(prefix).expect("Should resolve prefix");
    assert_eq!(matched, real_id);
}

// ---------------------------------------------------------------------------
// Absolute entities are refused before signing (0608)
// ---------------------------------------------------------------------------

fn cli_in(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .current_dir(dir)
        .args(args)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_CONFIG_SYSTEM")
        .output()
        .expect("spawn ledgerful")
}

fn git_in(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn cli_repo() -> TempDir {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git_in(root, &["init", "-q"]);
    git_in(root, &["config", "user.email", "fixture@example.test"]);
    git_in(root, &["config", "user.name", "Fixture"]);
    git_in(root, &["add", "-A"]);
    git_in(root, &["commit", "-qm", "base"]);
    let init = cli_in(root, &["init"]);
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    dir
}

fn status_counts(dir: &std::path::Path) -> (u64, u64) {
    let out = cli_in(dir, &["ledger", "status", "--all", "--json"]);
    assert!(
        out.status.success(),
        "status --all: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let num = |key: &str| -> u64 {
        s.split(&format!("\"{key}\":"))
            .nth(1)
            .and_then(|rest| {
                rest.trim_start()
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|v| v.parse().ok())
            })
            .unwrap_or(0)
    };
    (num("pendingCount"), num("historyCount"))
}

#[test]
fn absolute_entity_is_refused_by_every_writer() {
    let dir = cli_repo();
    let root = dir.path().canonicalize().unwrap();
    let verbatim = root.to_string_lossy().to_string();
    let plain = verbatim.trim_start_matches(r"\\?\").to_string();
    let before = status_counts(root.as_path());

    let mut cases: Vec<String> = vec![
        verbatim.clone(),
        plain.clone(),
        "/repo".to_string(),
        "/repo/a.txt".to_string(),
        r"C:\does\not\exist".to_string(),
        "C:foo".to_string(),
    ];
    if plain.len() > 2 {
        cases.push(plain[..2].to_string()); // drive-relative `C:`
    }

    for case in &cases {
        for args in [
            vec![
                "ledger",
                "atomic",
                case.as_str(),
                "-c",
                "FEATURE",
                "-s",
                "s",
                "-r",
                "r",
            ],
            vec![
                "ledger",
                "atomic",
                case.as_str(),
                "-c",
                "FEATURE",
                "-s",
                "s",
                "-r",
                "r",
                "--force",
            ],
            vec!["ledger", "start", case.as_str(), "-c", "FEATURE", "-m", "m"],
            vec![
                "ledger",
                "start",
                case.as_str(),
                "-c",
                "FEATURE",
                "-m",
                "m",
                "--force",
            ],
            vec!["ledger", "note", case.as_str(), "-m", "n"],
        ] {
            let out = cli_in(root.as_path(), &args);
            assert!(
                !out.status.success(),
                "{args:?} must refuse an absolute entity; stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("repo-relative"),
                "{args:?} refusal must be actionable: {stderr}"
            );
        }
    }

    let after = status_counts(root.as_path());
    assert_eq!(
        before, after,
        "a refused entity must not change pending or committed history"
    );
}

#[test]
fn relative_dot_entity_is_accepted_and_keeps_the_signature_chain() {
    let dir = cli_repo();
    let root = dir.path();

    let atomic = cli_in(
        root,
        &[
            "ledger", "atomic", ".", "-c", "FEATURE", "-s", "s", "-r", "r",
        ],
    );
    assert!(
        atomic.status.success(),
        "relative entity must be accepted: {}",
        String::from_utf8_lossy(&atomic.stderr)
    );

    let verify = cli_in(root, &["verify", "--chain", "--signatures"]);
    assert!(
        verify.status.success(),
        "signature chain must stay valid after a relative entity: {} {}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
    let printed = String::from_utf8_lossy(&verify.stdout);
    let valid = printed
        .split("Signature verification summary: ")
        .nth(1)
        .and_then(|rest| rest.split(" valid, 0 invalid, 0 skipped").next())
        .and_then(|count| count.trim().parse::<u32>().ok());
    assert!(valid.is_some_and(|count| count > 0), "{printed}");
}
