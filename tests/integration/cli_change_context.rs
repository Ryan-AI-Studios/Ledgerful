//! Track 0114: `ledgerful change-context` CLI integration.

use crate::common::{
    DirGuard, git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo,
};
use ledgerful::config::model::Config;
use ledgerful::ledger::{Category, TransactionManager, TransactionRequest};
use ledgerful::state::layout::Layout;
use ledgerful::state::storage::StorageManager;
use std::fs;
use tempfile::tempdir;

#[test]
fn change_context_json_is_single_object_empty_tree() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "hi").unwrap();
    git_add_and_commit(root, "init");

    // Minimal layout so storage opens.
    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout must be pure JSON");
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["status"], "empty");
    assert!(json.get("doctor").is_some());
    assert!(json.get("ledger").is_some());
    assert_eq!(json["ledger"]["pendingCount"], 0);
    assert_eq!(json["readSetCapped"], false);
    // No cli_summary prefix: first non-whitespace is '{'
    assert!(stdout.trim_start().starts_with('{'));
}

#[test]
fn change_context_pending_ledger_not_silent_empty() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "hi").unwrap();
    git_add_and_commit(root, "init");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let mut storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    {
        let mut mgr = TransactionManager::new(&mut storage, root.to_path_buf(), Config::default());
        mgr.start_change(TransactionRequest {
            category: Category::Feature,
            entity: "config".to_string(),
            ..Default::default()
        })
        .unwrap();
    }
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["status"], "ready");
    assert!(
        json["ledger"]["pendingCount"].as_u64().unwrap_or(0) >= 1,
        "pending ledger must be visible: {json}"
    );
    let summary = json["summary"].as_str().unwrap_or("");
    assert!(
        summary.to_lowercase().contains("pending"),
        "summary should mention pending: {summary}"
    );
}

#[test]
fn change_context_one_changed_file_ready() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    git_add_and_commit(root, "init");
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["status"], "ready");
    let read_set = json["readSet"].as_array().unwrap();
    assert!(
        read_set.iter().any(|e| {
            e["path"].as_str().unwrap_or("").contains("lib.rs")
                && e["reason"].as_str() == Some("changed")
        }),
        "readSet should include lib.rs: {read_set:?}"
    );
    assert!(json.get("riskLevel").is_some());
}

#[test]
fn change_context_max_files_capped() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    for name in ["a.rs", "b.rs", "c.rs"] {
        fs::write(root.join("src").join(name), "pub fn x() {}\n").unwrap();
    }
    git_add_and_commit(root, "init");
    for name in ["a.rs", "b.rs", "c.rs"] {
        fs::write(
            root.join("src").join(name),
            "pub fn x() {}\npub fn y() {}\n",
        )
        .unwrap();
    }

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) =
        run_cli_isolated(root, &["change-context", "--json", "--max-files", "1"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let read_set = json["readSet"].as_array().unwrap();
    assert!(read_set.len() <= 1);
    assert_eq!(json["readSetCapped"], true);
    assert!(
        json["readSetTotalCandidates"].as_u64().unwrap_or(0) > 1,
        "candidates should exceed cap: {json}"
    );
}

#[test]
fn change_context_base_ref_accepted() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("a.txt"), "1").unwrap();
    git_add_and_commit(root, "first");
    fs::write(root.join("b.txt"), "2").unwrap();
    git_add_and_commit(root, "second");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    // Working tree is clean at HEAD; --base-ref HEAD~1 must time-travel structure
    // so the file added in the second commit appears in the structural set.
    let (stdout, stderr, code) =
        run_cli_isolated(root, &["change-context", "--json", "--base-ref", "HEAD~1"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["baseRef"], "HEAD~1");
    // doctor + ledger always present (present-tense)
    assert!(json.get("doctor").is_some());
    assert!(json.get("ledger").is_some());
    assert_eq!(
        json["status"], "ready",
        "structure vs HEAD~1 should be non-empty: {json}"
    );
    let read_set = json["readSet"].as_array().unwrap();
    assert!(
        read_set
            .iter()
            .any(|e| e["path"].as_str().unwrap_or("").contains("b.txt")),
        "base-ref structure must include b.txt (added after HEAD~1): {read_set:?}"
    );
}

#[test]
fn change_context_base_ref_names_only_the_committed_edit() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    let before = "pub fn alpha() {}\n\npub fn beta() {}\n\npub fn gamma() {}\n\nfn helper() -> u32 {\n    1\n}\n";
    fs::write(root.join("src/lib.rs"), before).unwrap();
    git_add_and_commit(root, "first");
    fs::write(root.join("src/lib.rs"), before.replace("    1", "    2")).unwrap();
    git_add_and_commit(root, "edit helper");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) =
        run_cli_isolated(root, &["change-context", "--json", "--base-ref", "HEAD~1"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["status"], "ready", "{json}");
    let reasons = json["riskReasons"].as_array().unwrap();
    assert!(
        !reasons
            .iter()
            .any(|r| r.as_str().unwrap_or("").starts_with("Public symbol")),
        "untouched public functions must not be reported: {reasons:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str() == Some("Private code changed: src/lib.rs")),
        "the edit itself must show: {reasons:?}"
    );
    assert_eq!(
        json["agentSummary"]["topSymbols"],
        serde_json::json!(["helper"]),
        "{json}"
    );
}

#[test]
fn change_context_counts_the_risk_reasons_it_leaves_out() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    let source = |value: u32| -> String {
        let mut text = String::new();
        for n in 1..=8 {
            text.push_str(&format!("pub fn f{n}() -> u32 {{\n    {value}\n}}\n\n"));
        }
        text
    };
    fs::write(root.join("src/lib.rs"), source(1)).unwrap();
    git_add_and_commit(root, "init");
    fs::write(root.join("src/lib.rs"), source(2)).unwrap();
    git_add_and_commit(root, "edit all");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let run = |detail: &str| -> serde_json::Value {
        let args = [
            "change-context",
            "--json",
            "--base-ref",
            "HEAD~1",
            "--detail",
            detail,
        ];
        let (stdout, stderr, code) = run_cli_isolated(root, &args);
        assert_eq!(code, 0, "stderr={stderr}");
        serde_json::from_str(stdout.trim()).unwrap()
    };

    let minimal = run("minimal");
    let standard = run("standard");
    assert!(standard.get("riskReasonsOmitted").is_none(), "{standard}");
    let all = standard["riskReasons"].as_array().unwrap().len();
    assert!(all > 5, "{standard}");
    assert_eq!(
        minimal["riskReasons"].as_array().unwrap().len(),
        5,
        "{minimal}"
    );
    assert_eq!(
        minimal["riskReasonsOmitted"].as_u64(),
        Some(all as u64 - 5),
        "{minimal}"
    );
}

#[test]
fn change_context_invalid_base_ref_is_not_ready() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "hi").unwrap();
    git_add_and_commit(root, "init");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(
        root,
        &[
            "change-context",
            "--json",
            "--base-ref",
            "definitely-not-a-ref-0114",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(
        json["status"], "not_ready",
        "invalid base-ref must yield not_ready: {json}"
    );
    assert!(
        json["reason"].as_str().is_some_and(|r| !r.is_empty())
            || json["summary"]
                .as_str()
                .is_some_and(|s| s.to_lowercase().contains("not ready")),
        "must explain not_ready: {json}"
    );
    assert!(json.get("doctor").is_some());
    assert!(json.get("ledger").is_some());
    let next = json["nextActions"].as_array().cloned().unwrap_or_default();
    assert!(
        !next.is_empty(),
        "not_ready should suggest nextActions: {json}"
    );
}

#[test]
fn change_context_option_like_base_ref_is_not_ready() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "hi").unwrap();
    git_add_and_commit(root, "init");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let poison = root.join("poisoned-out.txt");
    // Use --base-ref=VALUE so clap does not re-parse the value as a flag.
    let flag = format!("--base-ref=--output={}", poison.display());
    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json", &flag]);
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(
        json["status"], "not_ready",
        "option-like base-ref must not succeed: {json}"
    );
    assert!(
        !poison.exists(),
        "option-like base-ref must not create poison file"
    );
}

#[test]
fn change_context_human_mode_nonempty() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "hi").unwrap();
    git_add_and_commit(root, "init");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context"]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(!stdout.trim().is_empty());
    assert!(
        stdout.contains("status") || stdout.contains("change-context"),
        "human output: {stdout}"
    );
}

/// 0127: pure-add package → changeHints greenfield + suggested tests / notes.
#[test]
fn change_context_greenfield_pure_add_package() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "hi").unwrap();
    git_add_and_commit(root, "init");

    // Dirty pure-add package (untracked → git status Added)
    fs::create_dir_all(root.join("src/newpkg")).unwrap();
    fs::write(root.join("src/newpkg/mod.rs"), "pub fn brand_new() {}\n").unwrap();
    fs::write(
        root.join("src/newpkg/cli.rs"),
        "pub fn run() { brand_new(); }\n",
    )
    .unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["status"], "ready");

    let hints = json
        .get("changeHints")
        .expect("changeHints must be present for pure-add package");
    assert_eq!(
        hints["kind"].as_str(),
        Some("greenfield"),
        "expected greenfield: {hints}"
    );
    let suggested = hints["suggestedTests"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let notes = hints["notes"].as_array().cloned().unwrap_or_default();
    assert!(
        !suggested.is_empty() || !notes.is_empty(),
        "suggestedTests >= 1 or honesty notes: {hints}"
    );
    let summary = json["summary"].as_str().unwrap_or("");
    assert!(
        summary.contains("greenfield-ish"),
        "summary must mention greenfield-ish: {summary}"
    );
    // No conductor / meshops product coupling in packet
    let raw = stdout.to_ascii_lowercase();
    assert!(!raw.contains("meshops"), "no meshops hardcode: {stdout}");
    assert!(!stdout.contains("0127-"), "no track-id coupling: {stdout}");
}

/// 0127: modify-only control must not false-greenfield.
#[test]
fn change_context_modify_only_not_false_greenfield() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    git_add_and_commit(root, "init");
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["status"], "ready");
    // changeHints may be present (kind none) when files changed
    if let Some(hints) = json.get("changeHints") {
        assert_ne!(
            hints["kind"].as_str(),
            Some("greenfield"),
            "modify-only must not be greenfield: {hints}"
        );
        let summary = json["summary"].as_str().unwrap_or("");
        assert!(
            !summary.contains("greenfield-ish"),
            "summary must not claim greenfield for modify-only: {summary}"
        );
    }
}

/// 0127: empty tree omits changeHints key.
#[test]
fn change_context_empty_omits_change_hints() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "hi").unwrap();
    git_add_and_commit(root, "init");

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["status"], "empty");
    assert!(
        json.get("changeHints").is_none(),
        "empty tree must omit changeHints: {json}"
    );
}

/// 0755: a new test file comes before more than ten mapped files, although its
/// path sorts last; then the file that covers the most of the change.
#[test]
fn change_context_suggests_the_changed_test_file_first() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn one() -> u32 {\n    1\n}\n\npub fn two() -> u32 {\n    2\n}\n",
    )
    .unwrap();
    git_add_and_commit(root, "init");
    fs::write(
        root.join("src/lib.rs"),
        "pub fn one() -> u32 {\n    10\n}\n\npub fn two() -> u32 {\n    20\n}\n",
    )
    .unwrap();
    fs::write(root.join("tests/zz_new.rs"), "#[test]\nfn added() {}\n").unwrap();

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    {
        let conn = storage.get_connection();
        let symbol = |path: &str, name: &str| -> (i64, i64) {
            conn.execute(
                "INSERT OR IGNORE INTO project_files
                 (file_path, language, content_hash, file_size, last_indexed_at)
                 VALUES (?1, 'Rust', 'h', 1, '2026-01-01T00:00:00Z')",
                [path],
            )
            .unwrap();
            let file: i64 = conn
                .query_row(
                    "SELECT id FROM project_files WHERE file_path = ?1",
                    [path],
                    |row| row.get(0),
                )
                .unwrap();
            conn.execute(
                "INSERT INTO project_symbols
                 (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
                 VALUES (?1, ?2, ?2, 'Function', '2026-01-01T00:00:00Z')",
                rusqlite::params![file, name],
            )
            .unwrap();
            (conn.last_insert_rowid(), file)
        };
        let link = |test: (i64, i64), tested: (i64, i64)| {
            conn.execute(
                "INSERT INTO test_mapping
                 (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id,
                  mapping_kind, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, 'IMPORT', '2026-01-01T00:00:00Z')",
                rusqlite::params![test.0, test.1, tested.0, tested.1],
            )
            .unwrap();
        };
        let one = symbol("src/lib.rs", "one");
        let two = symbol("src/lib.rs", "two");
        for i in 0..11 {
            let test = symbol(&format!("tests/t{i:02}.rs"), "check");
            link(test, one);
            if i == 10 {
                link(test, two);
            }
        }
    }
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let suggested = json["changeHints"]["suggestedTests"]
        .as_array()
        .expect("suggestedTests");
    assert_eq!(suggested.len(), 10, "{json}");
    assert_eq!(suggested[0]["path"], "tests/zz_new.rs", "{json}");
    assert_eq!(suggested[0]["kind"], "changed_test", "{json}");
    assert_eq!(suggested[1]["path"], "tests/t10.rs", "{json}");
    assert_eq!(suggested[2]["path"], "tests/t00.rs", "{json}");
    assert_eq!(
        json["agentSummary"]["suggestedTestsSample"],
        serde_json::json!(["tests/zz_new.rs", "tests/t10.rs", "tests/t00.rs"])
    );
    let summary = json["summary"].as_str().unwrap_or("");
    assert!(
        summary.contains("doctor health report missing"),
        "{summary}"
    );
}

#[test]
fn change_context_does_not_call_crate_items_public() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    let before = "pub(crate) fn helper() -> u32 {\n    1\n}\n\npub(super) fn gone() {}\n";
    fs::write(root.join("src/lib.rs"), before).unwrap();
    git_add_and_commit(root, "first");
    let after = "pub(crate) fn helper() -> u32 {\n    2\n}\n\npub(crate) fn fresh() {}\n";
    fs::write(root.join("src/lib.rs"), after).unwrap();

    let layout = Layout::new(root.to_string_lossy().as_ref());
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    storage.shutdown().unwrap();

    let _guard = DirGuard::new(root);
    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let reasons: Vec<&str> = json["riskReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason.as_str())
        .collect();
    for expected in [
        "Internal symbol added: fresh",
        "Internal symbol modified: helper",
        "Internal symbol removed: gone",
    ] {
        assert!(reasons.contains(&expected), "{expected}: {reasons:?}");
    }
    assert!(
        !reasons.iter().any(|reason| reason.starts_with("Public ")),
        "{reasons:?}"
    );
}

#[test]
#[allow(non_snake_case)]
fn change_context_lists_callers_of_the_edit_first__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    fs::write(root.join(".git/info/exclude"), "home/\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let util = "pub fn edited() -> u32 {\n    1\n}\n\npub fn kept() -> u32 {\n    2\n}\n";
    for (path, content) in [
        ("src/lib.rs", "mod a_kept;\nmod util;\nmod z_edited;\n"),
        ("src/util.rs", util),
        (
            "src/a_kept.rs",
            "pub fn first() {\n    crate::util::kept();\n}\n",
        ),
        (
            "src/z_edited.rs",
            "pub fn last() {\n    crate::util::edited();\n}\n",
        ),
    ] {
        fs::write(root.join(path), content).unwrap();
    }
    git_add_and_commit(root, "first");
    fs::write(root.join("src/util.rs"), util.replace("    1", "    3")).unwrap();
    git_add_and_commit(root, "edit one function");

    let _guard = DirGuard::new(root);
    let ledgerful = |args: &[&str]| {
        let (stdout, stderr, code) = run_cli_isolated(root, args);
        assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
        stdout
    };
    ledgerful(&["init"]);
    ledgerful(&["index"]);
    let change_context = || -> serde_json::Value {
        let stdout = ledgerful(&["change-context", "--json", "--base-ref", "HEAD~1"]);
        serde_json::from_str(stdout.trim()).unwrap()
    };

    let json = change_context();
    assert_eq!(
        json["agentSummary"]["mustTouchSample"],
        serde_json::json!(["src/z_edited.rs", "src/a_kept.rs"]),
        "{json}"
    );
    let blast_files: Vec<&str> = json["readSet"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["reason"] == "blast")
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert_eq!(blast_files, ["src/z_edited.rs", "src/a_kept.rs"], "{json}");

    let config_path = root.join(".ledgerful").join("config.toml");
    let config = fs::read_to_string(&config_path).unwrap();
    let capped = config.replacen("[impact]", "[impact]\nblast_fanout_per_hop = 1", 1);
    assert_ne!(capped, config, "no [impact] table: {config}");
    fs::write(&config_path, capped).unwrap();

    let json = change_context();
    assert_eq!(
        json["agentSummary"]["mustTouchSample"],
        serde_json::json!(["src/z_edited.rs"]),
        "{json}"
    );
    assert!(
        json["blast"]["honestyNotes"].to_string().contains(
            "Hop 1 fan-out capped at 1 (had 2 edges after pair collapse); \
             1 of 1 callers of edited or uncompared symbols shown"
        ),
        "{json}"
    );
}

/// 0827: two changed files with one public function each of the same name.
#[test]
#[allow(non_snake_case)]
fn change_context_says_which_file_a_repeated_name_is_in__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    fs::write(root.join(".git/info/exclude"), "home/\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let body = "pub fn load() -> u8 {\n    1\n}\n";
    for (path, content) in [
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        ("src/a.rs", body),
        ("src/b.rs", body),
    ] {
        fs::write(root.join(path), content).unwrap();
    }
    git_add_and_commit(root, "first");
    let (stdout, stderr, code) = run_cli_isolated(root, &["init"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    for path in ["src/a.rs", "src/b.rs"] {
        fs::write(root.join(path), body.replace('1', "2")).unwrap();
    }

    let (stdout, stderr, code) = run_cli_isolated(root, &["change-context", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let reasons = json["riskReasons"].as_array().unwrap();
    for expected in [
        "Public symbol modified: load in src/a.rs",
        "Public symbol modified: load in src/b.rs",
    ] {
        assert!(reasons.iter().any(|r| r == expected), "{expected}: {json}");
    }
    assert!(
        !reasons.iter().any(|r| r == "Public symbol modified: load"),
        "{json}"
    );
    let line = json["agentSummary"]["riskOneLiner"].as_str().unwrap();
    assert!(line.contains(" in src/"), "{json}");
}
