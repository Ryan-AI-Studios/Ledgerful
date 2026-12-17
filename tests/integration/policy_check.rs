//! Integration tests for `ledgerful policy check` (track 0049).
//!
//! Covers: JSON schema, each built-in rule, bypass-proof base-branch policy,
//! local no_pending_tx (sidecar), observe exit 0 / enforce exit 1, signing basis.

use ledgerful::commands::init::execute_init;
use ledgerful::commands::policy_check::{
    POLICY_CHECK_SCHEMA_VERSION, PolicyCheckReport, PolicyHeadline, PolicyRuleEvalStatus,
    PolicyViolation, VERIFICATION_MUST_PASS_IDLE_NOTE, evaluate_policy_check, execute_policy_check,
    parse_policy_toml,
};
use ledgerful::config::model::Config;

use ledgerful::ledger::transaction::TransactionManager;
use ledgerful::ledger::types::{
    Category, ChangeType, CommitRequest, EntryType, TransactionRequest,
};
use ledgerful::state::layout::Layout;
use ledgerful::state::storage::StorageManager;
use serial_test::serial;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;

use crate::common::{DirGuard, git_add_and_commit, non_interactive, setup_git_repo};

fn git_cmd(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_evaluation_identity(report: &PolicyCheckReport) {
    let e = &report.evaluation;
    assert_eq!(
        e.rules_declared, 5,
        "live emit rulesDeclared must be 5: {e:?}"
    );
    assert_eq!(
        e.rules_declared,
        e.rules_checked + e.rules_idle + e.rules_off + e.rules_skipped,
        "evaluation identity: {e:?}"
    );
    assert_eq!(e.rules_declared as usize, e.rules.len(), "{e:?}");
    let ids: Vec<&str> = e.rules.iter().map(|r| r.rule_id.as_str()).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "rules[] must be sorted by ruleId: {ids:?}");
}

fn write_policy(root: &Path, body: &str) {
    let dir = root.join(".ledgerful");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("policy.toml"), body).unwrap();
}

/// Force-add policy.toml (under gitignored `.ledgerful/`) and commit.
fn commit_policy(root: &Path, msg: &str) {
    git_cmd(root, &["add", "-f", ".ledgerful/policy.toml"]);
    // Stage other non-ignored changes too if present.
    let _ = Command::new("git")
        .args(["add", "-A"])
        .current_dir(root)
        .output();
    git_cmd(root, &["commit", "-m", msg, "--no-verify"]);
}

/// Seed a **bound** passing verification run (non-empty tx_id).
/// Unbound runs never satisfy `verification_must_pass`.
fn seed_passing_verification(root: &Path) {
    seed_bound_verification(root, true, "tx-seed-pass");
}

fn seed_bound_verification(root: &Path, overall_pass: bool, tx_id: &str) {
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    layout.ensure_state_dir().unwrap();
    let db_path = layout.state_subdir().join("ledger.db");
    let storage = StorageManager::init(db_path.as_std_path()).unwrap();
    storage
        .save_verification_run(
            &chrono::Utc::now().to_rfc3339(),
            Some("[]"),
            overall_pass,
            Some(tx_id),
        )
        .unwrap();
}

fn seed_bound_verification_with_plan(
    root: &Path,
    overall_pass: bool,
    tx_id: &str,
    plan_json: &str,
) {
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    layout.ensure_state_dir().unwrap();
    let db_path = layout.state_subdir().join("ledger.db");
    let storage = StorageManager::init(db_path.as_std_path()).unwrap();
    storage
        .save_verification_run(
            &chrono::Utc::now().to_rfc3339(),
            Some(plan_json),
            overall_pass,
            Some(tx_id),
        )
        .unwrap();
}

/// Commit a ledger entry for `entity` and return its tx_id (for binding verifies).
fn commit_entry_return_tx(root: &Path, entity: &str, summary: &str) -> String {
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    layout.ensure_state_dir().unwrap();
    let db_path = layout.state_subdir().join("ledger.db");
    let mut storage = StorageManager::init(db_path.as_std_path()).unwrap();
    let mut config = Config::default();
    config.gate.mode = "enforce".to_string();
    config.intent.require_signing = false;
    let mut tx_mgr = TransactionManager::new(&mut storage, root.to_path_buf(), config);
    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Feature,
            entity: entity.to_string(),
            ..Default::default()
        })
        .unwrap();
    tx_mgr
        .commit_change(
            tx_id.clone(),
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: summary.to_string(),
                reason: "policy_check test".to_string(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    tx_id
}

fn commit_signed_entry(root: &Path, entity: &str, summary: &str) {
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    layout.ensure_state_dir().unwrap();
    let db_path = layout.state_subdir().join("ledger.db");
    let mut storage = StorageManager::init(db_path.as_std_path()).unwrap();
    let mut config = Config::default();
    config.gate.mode = "enforce".to_string();
    config.intent.require_signing = false;
    let mut tx_mgr = TransactionManager::new(&mut storage, root.to_path_buf(), config);
    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Feature,
            entity: entity.to_string(),
            ..Default::default()
        })
        .unwrap();
    tx_mgr
        .commit_change(
            tx_id,
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: summary.to_string(),
                reason: "policy_check test".to_string(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
}

/// Commit an Architecture / is_breaking ADR entry with the given entity scope.
fn commit_adr_entry(root: &Path, entity: &str) {
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    let db_path = layout.state_subdir().join("ledger.db");
    let mut storage = StorageManager::init(db_path.as_std_path()).unwrap();
    let mut config = Config::default();
    config.gate.mode = "enforce".to_string();
    let mut tx_mgr = TransactionManager::new(&mut storage, root.to_path_buf(), config);
    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Architecture,
            entity: entity.to_string(),
            ..Default::default()
        })
        .unwrap();
    tx_mgr
        .commit_change(
            tx_id,
            CommitRequest {
                change_type: ChangeType::Create,
                summary: format!("ADR covering {entity}"),
                reason: "high-risk change requires covering ADR".to_string(),
                entry_type: Some(EntryType::Architecture),
                is_breaking: true,
                ..Default::default()
            },
            false,
        )
        .unwrap();
}

/// Minimal green workspace for policy check: init + verification pass + no pending.
fn setup_green_repo(root: &Path) {
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    seed_passing_verification(root);
    // Commit init side-effects (.gitignore, etc.) so later PR ranges only
    // include intentional files — full change-set coverage requires every path.
    git_add_and_commit_if_dirty(root, "commit init artifacts");
}

/// `git add -A` + commit only when the worktree is dirty (no-op if clean).
fn git_add_and_commit_if_dirty(dir: &Path, msg: &str) {
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir)
        .output()
        .expect("git status");
    assert!(status.status.success(), "git status failed");
    if !status.stdout.is_empty() {
        git_add_and_commit(dir, msg);
    }
}

// ---------------------------------------------------------------------------
// JSON schema
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn policy_check_json_schema_version_and_fields__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Relax risk/ADR/signed rules so a fresh init is clean enough.
    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = true
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(None, None, None).unwrap();

    assert_eq!(report.schema_version, POLICY_CHECK_SCHEMA_VERSION);
    assert!(
        report.passed,
        "green repo with risk off must pass: {:?}",
        report.violations
    );
    assert_eq!(report.status, PolicyHeadline::Pass);
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["schemaVersion"], 1);
    assert!(json["violations"].is_array());
    assert!(json.get("passed").is_some());
    assert!(json.get("mode").is_some());
    assert!(json.get("policySource").is_some());
    // camelCase keys only (no snake_case).
    assert!(json.get("schema_version").is_none());
    assert!(json.get("policy_source").is_none());
}

// ---------------------------------------------------------------------------
// Observe vs enforce exit behaviour
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn observe_mode_never_exits_nonzero__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Force a violation: no verification would fail, but we seed one that fails.
    // Clearer: leave verification_must_pass on and remove runs by writing a
    // policy that requires signed entries on an unsigned ledger, or create pending.
    write_policy(
        root,
        r#"
preset = "observe"
[rules]
require_signed_entries = true
no_pending_tx = true
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    // Create a pending tx so there is a definite violation.
    {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        let db_path = layout.state_subdir().join("ledger.db");
        let mut storage = StorageManager::init(db_path.as_std_path()).unwrap();
        let config = Config::default();
        let mut tx_mgr = TransactionManager::new(&mut storage, root.to_path_buf(), config);
        let _ = tx_mgr
            .start_change(TransactionRequest {
                category: Category::Feature,
                entity: "src/pending.rs".to_string(),
                ..Default::default()
            })
            .unwrap();
    }

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert_eq!(report.mode, "observe");
    assert!(!report.passed, "should have violations");
    assert_eq!(report.status, PolicyHeadline::Fail);
    assert!(
        report.violations.iter().all(|v| v.severity == "warn"),
        "observe marks severity warn: {:?}",
        report.violations
    );

    // execute must return Ok even with violations in observe.
    let result = execute_policy_check(None, None, None, Some("json".into()));
    assert!(
        result.is_ok(),
        "observe must exit 0 (Ok): {:?}",
        result.err()
    );
}

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn enforce_mode_exits_nonzero_on_violation__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = true
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        let db_path = layout.state_subdir().join("ledger.db");
        let mut storage = StorageManager::init(db_path.as_std_path()).unwrap();
        let config = Config::default();
        let mut tx_mgr = TransactionManager::new(&mut storage, root.to_path_buf(), config);
        let _ = tx_mgr
            .start_change(TransactionRequest {
                category: Category::Feature,
                entity: "src/pending.rs".to_string(),
                ..Default::default()
            })
            .unwrap();
    }

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert_eq!(report.mode, "enforce");
    assert!(!report.passed);
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "no_pending_tx")
    );
    assert!(report.violations.iter().all(|v| v.severity == "error"));

    let result = execute_policy_check(None, None, None, Some("json".into()));
    assert!(result.is_err(), "enforce must exit nonzero on violation");
}

// ---------------------------------------------------------------------------
// no_pending_tx local (DoD-1c) — sidecar + pending DB + --pr contrast
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn no_pending_tx_fails_locally_on_sidecar__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Need a committed base for --pr range, plus a second commit so HEAD~1...HEAD works.
    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = true
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy for sidecar contrast");
    fs::write(root.join("extra.txt"), "pr change\n").unwrap();
    git_add_and_commit(root, "extra commit for pr range");

    // Write pending_hook_tx sidecar (local-only signal).
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    let sidecar = layout.state_subdir().join("pending_hook_tx");
    fs::write(
        sidecar.as_std_path(),
        r#"{"tx_id":"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee","commit_msg_hash":"deadbeef","summary":"x","reason":"y"}"#,
    )
    .unwrap();

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    // Local mode → must flag sidecar.
    let local = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        local
            .violations
            .iter()
            .any(|v| v.rule_id == "no_pending_tx" && v.file.contains("pending_hook_tx")),
        "local mode must flag sidecar: {:?}",
        local.violations
    );
    assert_eq!(local.status, PolicyHeadline::Fail);

    // --pr mode → committed range only; NO sidecar-based no_pending_tx violation.
    let pr = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        !pr.violations.iter().any(|v| v.rule_id == "no_pending_tx"),
        "--pr must not flag pending workspace state: {:?}",
        pr.violations
    );
    assert_evaluation_identity(&pr);
    assert_eq!(
        pr.evaluation
            .rules
            .iter()
            .find(|r| r.rule_id == "no_pending_tx")
            .map(|r| r.status),
        Some(PolicyRuleEvalStatus::Skipped),
        "--pr no_pending_tx must be skipped: {:?}",
        pr.evaluation.rules
    );
    assert_eq!(pr.status, PolicyHeadline::Pass);
}

/// DoD-1c / CX-P2: pending DB txs are workspace state; `--pr` skips them.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn no_pending_tx_db_pending_local_only_skipped_in_pr__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = true
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy for pending-db contrast");
    fs::write(root.join("extra.txt"), "pr change\n").unwrap();
    git_add_and_commit(root, "extra commit for pr range");

    // Pending DB transaction (local workspace state).
    force_pending_violation(root);
    // Optional sidecar alongside pending DB.
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    let sidecar = layout.state_subdir().join("pending_hook_tx");
    fs::write(
        sidecar.as_std_path(),
        r#"{"tx_id":"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee","commit_msg_hash":"deadbeef","summary":"x","reason":"y"}"#,
    )
    .unwrap();

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    let local = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        local
            .violations
            .iter()
            .any(|v| v.rule_id == "no_pending_tx" && v.file.contains("ledger.db")),
        "local mode must flag pending DB tx: {:?}",
        local.violations
    );
    assert!(
        local
            .violations
            .iter()
            .any(|v| v.rule_id == "no_pending_tx" && v.file.contains("pending_hook_tx")),
        "local mode must also flag sidecar: {:?}",
        local.violations
    );

    let pr = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        !pr.violations.iter().any(|v| v.rule_id == "no_pending_tx"),
        "--pr must skip pending DB txs and sidecar (committed range only): {:?}",
        pr.violations
    );
}

// ---------------------------------------------------------------------------
// verification_must_pass
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_fails_when_no_runs__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    // 0214: retarget CX2-P1 onto an explicit dirty file so the assertion
    // does not depend on untracked init leftovers.
    fs::write(root.join("dirty.txt"), "uncommitted\n").unwrap();

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"
                && v.message.contains("bound to a transaction")),
        "{:?}",
        report.violations
    );
}

/// CX2-P1: unbound-only runs never satisfy verification_must_pass.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_rejects_unbound_only_runs__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    // 0214: retarget CX2-P1 onto an explicit dirty file so the assertion
    // does not depend on untracked init leftovers.
    fs::write(root.join("dirty.txt"), "uncommitted\n").unwrap();

    // Passing unbound run must not satisfy the rule.
    {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        let db_path = layout.state_subdir().join("ledger.db");
        let storage = StorageManager::init(db_path.as_std_path()).unwrap();
        storage
            .save_verification_run(&chrono::Utc::now().to_rfc3339(), Some("[]"), true, None)
            .unwrap();
    }

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"
                && v.message.contains("bound to a transaction")),
        "unbound-only must not satisfy: {:?}",
        report.violations
    );
}

/// 0214-A: idle local target + no bound run is a note, not a violation.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_idle_no_runs_is_note__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    git_add_and_commit_if_dirty(root, "commit init artifacts");
    // Watch-ignored build artifacts must not defeat idle (live engine `target/`).
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(root.join("target/junk"), "build artifact\n").unwrap();

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        report.passed,
        "idle + no bound must pass: {:?}",
        report.violations
    );
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "idle must not emit verification_must_pass violation: {:?}",
        report.violations
    );
    assert!(
        report
            .notes
            .iter()
            .any(|n| n == VERIFICATION_MUST_PASS_IDLE_NOTE),
        "expected idle note, got {:?}",
        report.notes
    );
    assert_eq!(report.status, PolicyHeadline::Idle);
    assert_eq!(report.policy_source, "local");
}

/// 0292: synthesized idle (no policy.toml) is idle JSON, not a merge-gate pass.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_synthesized_idle_is_idle_pass__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    git_add_and_commit_if_dirty(root, "commit init artifacts");
    // Defense only: init does not write policy.toml (verify auto-policy ≠ this file).
    let _ = fs::remove_file(root.join(".ledgerful").join("policy.toml"));
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(root.join("target/junk"), "build artifact\n").unwrap();

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert_eq!(report.policy_source, "synthesized");
    assert!(
        report.passed,
        "synthesized idle must pass: {:?}",
        report.violations
    );
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "synthesized idle must not emit verification_must_pass: {:?}",
        report.violations
    );
    assert!(
        report
            .notes
            .iter()
            .any(|n| n == VERIFICATION_MUST_PASS_IDLE_NOTE),
        "expected idle note, got {:?}",
        report.notes
    );
    assert!(report.idle, "synthesized idle must set idle: true");
    assert_eq!(report.status, PolicyHeadline::Idle);
    assert_evaluation_identity(&report);
    assert!(
        report.evaluation.rules_idle >= 1,
        "synthesized idle must count idle rules: {:?}",
        report.evaluation
    );
    assert_eq!(report.evaluation.rules_declared, 5);
    assert!(
        report.evaluation.rules.iter().any(
            |r| r.rule_id == "verification_must_pass" && r.status == PolicyRuleEvalStatus::Idle
        ),
        "verification_must_pass must be idle: {:?}",
        report.evaluation.rules
    );
}

/// 0325 DoD-2: local policy.toml `off` thresholds are `off`, not checked/idle.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn evaluation_off_thresholds_are_off__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    git_add_and_commit_if_dirty(root, "commit init artifacts");
    write_policy(
        root,
        r#"
preset = "observe"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(!report.idle, "local write must not be synthesized idle");
    assert_eq!(report.status, PolicyHeadline::Pass);
    assert_eq!(report.policy_source, "local");
    assert_evaluation_identity(&report);
    for id in ["fail_on", "max_risk_without_adr"] {
        assert_eq!(
            report
                .evaluation
                .rules
                .iter()
                .find(|r| r.rule_id == id)
                .map(|r| r.status),
            Some(PolicyRuleEvalStatus::Off),
            "{id} must be off: {:?}",
            report.evaluation.rules
        );
    }
    assert_eq!(report.evaluation.rules_off, 2);
    assert_eq!(report.evaluation.rules_skipped, 3);
}

/// 0214-A: idle local target + unbound-only passing run is still a note.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_idle_unbound_only_is_note__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();

    {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        let db_path = layout.state_subdir().join("ledger.db");
        let storage = StorageManager::init(db_path.as_std_path()).unwrap();
        storage
            .save_verification_run(&chrono::Utc::now().to_rfc3339(), Some("[]"), true, None)
            .unwrap();
    }
    git_add_and_commit_if_dirty(root, "commit init artifacts");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        report.passed,
        "idle + unbound-only must pass: {:?}",
        report.violations
    );
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "idle unbound-only must not emit verification_must_pass violation: {:?}",
        report.violations
    );
    assert!(
        report
            .notes
            .iter()
            .any(|n| n == VERIFICATION_MUST_PASS_IDLE_NOTE),
        "expected idle note, got {:?}",
        report.notes
    );
}

/// 0214-A2: `--pr` empty change set + no bound + rule on is the same idle note.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_pr_empty_range_no_bound_is_note__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    git_add_and_commit_if_dirty(root, "commit init artifacts");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base with verification_must_pass on");

    let report = evaluate_policy_check(Some("HEAD...HEAD"), None, None).unwrap();
    assert!(
        report.passed,
        "idle --pr empty range must pass: {:?}",
        report.violations
    );
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "empty --pr + no bound must not emit verification_must_pass: {:?}",
        report.violations
    );
    assert!(
        report
            .notes
            .iter()
            .any(|n| n == VERIFICATION_MUST_PASS_IDLE_NOTE),
        "expected idle note, got {:?}",
        report.notes
    );
}

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_fails_when_last_run_failed__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Overwrite with a bound failing run (newer than green seed).
    seed_bound_verification(root, false, "tx-fail-bound");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"
                && v.message.contains("overall_pass is false")),
        "{:?}",
        report.violations
    );
}

/// CX2-P1: bound passing run satisfies local verification_must_pass.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_bound_pass_succeeds__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    seed_bound_verification(root, true, "tx-local-pass");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "bound pass must satisfy: {:?}",
        report.violations
    );
}

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_bound_no_checks_run_still_satisfies__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    seed_bound_verification_with_plan(
        root,
        true,
        "tx-local-no-checks",
        r#"{"steps":[],"noChecks":"documents-only"}"#,
    );

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "bound no-checks pass must satisfy: {:?}",
        report.violations
    );
}

/// CX2-P1: --pr mode — bound run for unrelated entity does not cover change set.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_pr_unrelated_entity_does_not_cover__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    {
        let _guard = DirGuard::new(root);
        execute_init(false, false).unwrap();
    }

    // Bound verify for an entity that will NOT cover the PR path.
    let tx_id = commit_entry_return_tx(root, "docs/unrelated.md", "unrelated work");
    seed_bound_verification(root, true, &tx_id);

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy");

    // PR changes a high-risk-ish path not covered by the bound entity.
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/new_feature.rs"), "fn x() {}\n").unwrap();
    git_add_and_commit(root, "pr change");

    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"
                && v.message
                    .contains("do not cover the full evaluation target")),
        "unrelated bound entity must not cover PR change set: {:?}",
        report.violations
    );
}

/// CX2-P1: --pr mode — bound run whose entity covers a changed path + pass → ok.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_pr_covering_bound_pass__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    {
        let _guard = DirGuard::new(root);
        execute_init(false, false).unwrap();
    }

    // Entity scope "src" covers later src/* PR changes.
    let tx_id = commit_entry_return_tx(root, "src", "src module work");
    seed_bound_verification(root, true, &tx_id);

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy");

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/new_feature.rs"), "fn x() {}\n").unwrap();
    git_add_and_commit(root, "pr change");

    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "covering bound pass must satisfy: {:?}",
        report.violations
    );
}

/// CX3: multi-file PR — bound pass covering only one of two paths still violates.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_pr_partial_path_cover_violates__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    {
        let _guard = DirGuard::new(root);
        execute_init(false, false).unwrap();
    }

    // Bound pass only for Cargo.toml — does not cover src/*.
    let tx_id = commit_entry_return_tx(root, "Cargo.toml", "cargo-only work");
    seed_bound_verification(root, true, &tx_id);

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy");

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/new.rs"), "fn x() {}\n").unwrap();
    git_add_and_commit(root, "pr multi-file");

    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"
                && v.message
                    .contains("do not cover the full evaluation target")
                && v.message.contains("uncovered")),
        "partial bound cover must violate full change-set coverage: {:?}",
        report.violations
    );
}

/// CX3: multi-file PR — bound passes whose entities cover every path → ok.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_pr_full_path_cover_passes__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    {
        let _guard = DirGuard::new(root);
        execute_init(false, false).unwrap();
    }

    let tx_cargo = commit_entry_return_tx(root, "Cargo.toml", "cargo work");
    seed_bound_verification(root, true, &tx_cargo);
    let tx_src = commit_entry_return_tx(root, "src", "src module work");
    seed_bound_verification(root, true, &tx_src);

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy");

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/new.rs"), "fn x() {}\n").unwrap();
    git_add_and_commit(root, "pr multi-file full cover");

    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "full bound cover must satisfy: {:?}",
        report.violations
    );
}

/// CX4: newer failing bound run for a path vetoes an older pass for that path.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn verification_must_pass_pr_newer_fail_vetoes_older_pass__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    let _ni = non_interactive();
    {
        let _guard = DirGuard::new(root);
        execute_init(false, false).unwrap();
    }

    // Older pass for Cargo.toml, then a newer fail for the same entity scope.
    let tx_pass = commit_entry_return_tx(root, "Cargo.toml", "older pass work");
    seed_bound_verification(root, true, &tx_pass);
    let tx_fail = commit_entry_return_tx(root, "Cargo.toml", "newer fail work");
    seed_bound_verification(root, false, &tx_fail);

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy");

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    git_add_and_commit(root, "pr cargo change");

    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"
                && v.message.contains("overall_pass=false")),
        "newer fail must veto older pass: {:?}",
        report.violations
    );
}

/// CX2-P2: require_signed_entries fail-closed when ledger.db absent.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn require_signed_entries_fails_when_ledger_db_absent__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git_add_and_commit(root, "initial");

    // Policy only — no init / no ledger.db.
    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = true
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "require_signed_entries"
                && v.message.contains("ledger DB not present")),
        "{:?}",
        report.violations
    );
}

// ---------------------------------------------------------------------------
// require_signed_entries
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn require_signed_entries_flags_unsigned__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Commit an entry without forcing signatures (require_signing=false default).
    commit_signed_entry(root, "src/foo.rs", "unsigned-ish entry");

    // Force-clear signature columns to guarantee missing signatures.
    {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        let db_path = layout.state_subdir().join("ledger.db");
        let storage = StorageManager::init(db_path.as_std_path()).unwrap();
        storage
            .get_connection()
            .execute(
                "UPDATE ledger_entries SET signature = NULL, public_key = NULL",
                [],
            )
            .unwrap();
    }

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = true
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "require_signed_entries"),
        "{:?}",
        report.violations
    );
}

// ---------------------------------------------------------------------------
// fail_on / max_risk_without_adr
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn fail_on_high_triggers_on_sensitive_path__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Touch a sensitive path so scan risk becomes High.
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    git_add_and_commit(root, "add cargo");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "high"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        report.violations.iter().any(|v| v.rule_id == "fail_on"),
        "expected fail_on for high-risk PR: {:?}",
        report.violations
    );
}

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn max_risk_without_adr_requires_adr_on_high_risk__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    git_add_and_commit(root, "add cargo");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "high"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    // 1) High risk (Cargo.toml) with NO covering ADR → violation.
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "max_risk_without_adr"
                && v.message
                    .contains("does not cover the full high-risk change set")),
        "high risk without covering ADR must violate: {:?}",
        report.violations
    );

    // 2) Unrelated ADR (entity for a different path) → still violation.
    commit_adr_entry(root, "docs/unrelated");
    let report_unrelated = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        report_unrelated
            .violations
            .iter()
            .any(|v| v.rule_id == "max_risk_without_adr"),
        "unrelated ADR must NOT clear max_risk_without_adr: {:?}",
        report_unrelated.violations
    );

    // 3) Covering ADR (entity matching the high-risk path) → no violation.
    commit_adr_entry(root, "Cargo.toml");
    let report_covered = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        !report_covered
            .violations
            .iter()
            .any(|v| v.rule_id == "max_risk_without_adr"),
        "covering ADR entity=Cargo.toml must satisfy max_risk_without_adr: {:?}",
        report_covered.violations
    );
}

/// ADR document path covers itself; non-ADR high-risk path still needs an entity.
/// Full coverage: entity covers Cargo.toml + ADR doc path self-covers.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn max_risk_without_adr_cleared_by_changed_adr_document__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Entity covers the high-risk non-ADR path; ADR doc path covers itself.
    commit_adr_entry(root, "Cargo.toml");

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("docs").join("adr")).unwrap();
    fs::write(
        root.join("docs").join("adr").join("0001-cargo.md"),
        "# ADR: accept Cargo.toml change\n",
    )
    .unwrap();
    git_add_and_commit(root, "high risk with adr doc");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "high"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "max_risk_without_adr"),
        "entity-covered Cargo.toml + ADR document path must fully cover: {:?}",
        report.violations
    );
}

/// CX3: multi-file — ADR entity covers only Cargo.toml; src/new.rs uncovered → still violates.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn max_risk_without_adr_partial_path_cover_violates__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/new.rs"), "fn x() {}\n").unwrap();
    git_add_and_commit(root, "multi-file high risk");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "high"
fail_on = "off"
"#,
    );

    // ADR covers only Cargo.toml — not src/new.rs.
    commit_adr_entry(root, "Cargo.toml");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "max_risk_without_adr"
                && v.message
                    .contains("does not cover the full high-risk change set")
                && (v.message.contains("src/new.rs") || v.message.contains("uncovered"))),
        "partial ADR cover must still violate: {:?}",
        report.violations
    );
}

/// CX3: multi-file — ADR entities cover every changed path → no violation.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn max_risk_without_adr_full_path_cover_passes__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/new.rs"), "fn x() {}\n").unwrap();
    git_add_and_commit(root, "multi-file high risk");

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "high"
fail_on = "off"
"#,
    );

    commit_adr_entry(root, "Cargo.toml");
    commit_adr_entry(root, "src");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "max_risk_without_adr"),
        "full ADR cover must satisfy: {:?}",
        report.violations
    );
}

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn cli_fail_on_overrides_config__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"t\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    git_add_and_commit(root, "add cargo");

    // Config has fail_on=off, CLI overrides to high.
    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), Some("high"), None).unwrap();
    assert!(
        report.violations.iter().any(|v| v.rule_id == "fail_on"),
        "CLI --fail-on high must override config: {:?}",
        report.violations
    );
}

// ---------------------------------------------------------------------------
// DoD-1b: bypass-proof base-branch policy
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn base_branch_policy_not_bypassed_by_pr_head_edit__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();

    // Base commit with enforce policy requiring verification_must_pass.
    // (no_pending_tx is local-only under DoD-1c / CX-P2, so bypass proof uses a
    // rule that still evaluates under --pr.)
    let _ni = non_interactive();
    {
        let _guard = DirGuard::new(root);
        execute_init(false, false).unwrap();
    }
    // Seed a failing verification so base policy must flag it.
    {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        layout.ensure_state_dir().unwrap();
        let db_path = layout.state_subdir().join("ledger.db");
        let storage = StorageManager::init(db_path.as_std_path()).unwrap();
        storage
            .save_verification_run(&chrono::Utc::now().to_rfc3339(), Some("[]"), false, None)
            .unwrap();
    }

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    // policy.toml lives under gitignored .ledgerful/ — force-add for base branch.
    commit_policy(root, "base with enforce policy");

    // Remember base ref name (main or master depending on git config).
    let base_ref = {
        let out = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(root)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    // Create a branch and weaken the policy in the PR head.
    git_cmd(root, &["checkout", "-b", "pr-branch"]);
    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    fs::write(root.join("pr.txt"), "pr change\n").unwrap();
    // Force-add the weakened policy so git has a PR-head copy (must still be ignored).
    git_cmd(root, &["add", "-f", ".ledgerful/policy.toml"]);
    git_cmd(root, &["add", "pr.txt"]);
    git_cmd(root, &["commit", "-m", "pr weakens policy", "--no-verify"]);

    let _guard = DirGuard::new(root);

    // Without --policy, --pr must load base-branch policy (verification_must_pass=true).
    let range = format!("{}...HEAD", base_ref);
    let report = evaluate_policy_check(Some(&range), None, None).unwrap();

    assert_eq!(
        report.policy_source, "base-branch",
        "PR mode without --policy must use base-branch source"
    );
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "base policy still enforces verification_must_pass despite PR disabling it: {:?}",
        report.violations
    );

    // Explicit trusted --policy that disables the rule should use trusted-path
    // and pass that rule (proves --policy is the intentional override path).
    let trusted = root.join("trusted-policy.toml");
    fs::write(
        &trusted,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    )
    .unwrap();
    let report2 =
        evaluate_policy_check(Some("HEAD~1...HEAD"), None, Some(trusted.as_path())).unwrap();
    assert_eq!(report2.policy_source, "trusted-path");
    assert!(
        !report2
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"),
        "trusted path may disable the rule: {:?}",
        report2.violations
    );
}

// ---------------------------------------------------------------------------
// Synthesized defaults from gate.mode (DoD-3 / 0050 subsumption)
// ---------------------------------------------------------------------------

fn set_gate_mode(root: &Path, mode: &str) {
    let config_path = root.join(".ledgerful").join("config.toml");
    let mut cfg = fs::read_to_string(&config_path).unwrap_or_default();
    if !cfg.contains("[gate]") {
        cfg.push_str(&format!("\n[gate]\nmode = \"{mode}\"\n"));
    } else if cfg.contains("mode = \"observe\"") || cfg.contains("mode = \"enforce\"") {
        cfg = cfg.replace("mode = \"observe\"", &format!("mode = \"{mode}\""));
        cfg = cfg.replace("mode = \"enforce\"", &format!("mode = \"{mode}\""));
    } else {
        cfg.push_str(&format!("mode = \"{mode}\"\n"));
    }
    fs::write(&config_path, cfg).unwrap();
}

fn force_pending_violation(root: &Path) {
    let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
    let db_path = layout.state_subdir().join("ledger.db");
    let mut storage = StorageManager::init(db_path.as_std_path()).unwrap();
    let config = Config::default();
    let mut tx_mgr = TransactionManager::new(&mut storage, root.to_path_buf(), config);
    let _ = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Feature,
            entity: "src/pending.rs".to_string(),
            ..Default::default()
        })
        .unwrap();
}

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn missing_policy_file_synthesizes_from_gate_mode__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);
    // Ensure no policy.toml
    let policy = root.join(".ledgerful").join("policy.toml");
    let _ = fs::remove_file(&policy);

    set_gate_mode(root, "enforce");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(None, Some("off"), None).unwrap();
    // Synthesized (no file loaded) → policySource=synthesized; mode from gate.mode.
    assert_eq!(report.mode, "enforce");
    assert_eq!(report.policy_source, "synthesized");
}

/// DoD-3: no policy.toml + gate.mode=observe → synthesize observe; never exit nonzero.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn no_policy_gate_observe_never_exits_nonzero_on_violations__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);
    let _ = fs::remove_file(root.join(".ledgerful").join("policy.toml"));
    set_gate_mode(root, "observe");
    force_pending_violation(root);

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    let report = evaluate_policy_check(None, Some("off"), None).unwrap();
    assert_eq!(report.mode, "observe");
    assert_eq!(report.policy_source, "synthesized");
    assert!(
        !report.passed,
        "pending tx must produce violations: {:?}",
        report.violations
    );
    assert!(
        report.violations.iter().all(|v| v.severity == "warn"),
        "observe severities must be warn: {:?}",
        report.violations
    );

    let result = execute_policy_check(None, Some("off".into()), None, Some("json".into()));
    assert!(
        result.is_ok(),
        "observe synthesize must never exit nonzero: {:?}",
        result.err()
    );
}

/// DoD-3: no policy.toml + gate.mode=enforce → synthesize enforce; exit nonzero on violations.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn no_policy_gate_enforce_exits_nonzero_on_violations__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);
    let _ = fs::remove_file(root.join(".ledgerful").join("policy.toml"));
    set_gate_mode(root, "enforce");
    force_pending_violation(root);

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    let report = evaluate_policy_check(None, Some("off"), None).unwrap();
    assert_eq!(report.mode, "enforce");
    assert_eq!(report.policy_source, "synthesized");
    assert!(!report.passed);
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "no_pending_tx"),
        "{:?}",
        report.violations
    );
    assert!(report.violations.iter().all(|v| v.severity == "error"));

    let result = execute_policy_check(None, Some("off".into()), None, Some("json".into()));
    assert!(
        result.is_err(),
        "enforce synthesize must exit nonzero on violations"
    );
}

// ---------------------------------------------------------------------------
// R1-P1: --pr CI-safe defaults when preset omitted / policy missing
// ---------------------------------------------------------------------------

/// Base policy with rules but no `preset`; working-tree gate.mode=observe;
/// `--pr` with a forced violation must use enforce and exit nonzero.
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn pr_mode_defaults_to_enforce_when_preset_omitted__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "base\n").unwrap();

    let _ni = non_interactive();
    {
        let _guard = DirGuard::new(root);
        execute_init(false, false).unwrap();
    }
    // Bound failing verification that covers the upcoming PR path (entity=pr.txt).
    let tx_id = commit_entry_return_tx(root, "pr.txt", "prep entity for cover");
    seed_bound_verification(root, false, &tx_id);

    // Working-tree gate.mode is observe — must NOT leak into --pr preset default.
    set_gate_mode(root, "observe");

    // Base policy: rules present, preset intentionally omitted.
    write_policy(
        root,
        r#"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );
    commit_policy(root, "base policy without preset");

    let base_ref = {
        let out = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(root)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    // PR-range commit so the range is non-empty; path matches bound entity.
    fs::write(root.join("pr.txt"), "change\n").unwrap();
    git_add_and_commit(root, "pr change");

    let _guard = DirGuard::new(root);
    let range = format!("{base_ref}...HEAD");
    let report = evaluate_policy_check(Some(&range), None, None).unwrap();

    assert_eq!(
        report.policy_source, "base-branch",
        "base policy.toml was loaded via git show"
    );
    assert_eq!(
        report.mode, "enforce",
        "--pr with omitted preset must default to enforce, not working-tree gate.mode=observe"
    );
    assert!(
        !report.passed
            && report
                .violations
                .iter()
                .any(|v| v.rule_id == "verification_must_pass"),
        "expected forced verification_must_pass violation: {:?}",
        report.violations
    );
    assert!(report.violations.iter().all(|v| v.severity == "error"));

    let result = execute_policy_check(Some(range), None, None, Some("json".into()));
    assert!(
        result.is_err(),
        "--pr omitted-preset must exit nonzero on violations (CI-safe enforce): {:?}",
        result.err()
    );
}

/// Missing base policy.toml under `--pr` synthesizes CI-safe enforce (ledger rules off).
#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn pr_mode_missing_base_policy_synthesizes_enforce__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);
    // No policy.toml anywhere.
    let _ = fs::remove_file(root.join(".ledgerful").join("policy.toml"));
    set_gate_mode(root, "observe");

    // Sensitive path so fail_on=high (CI-safe default) fires when not overridden.
    fs::create_dir_all(root.join(".github/workflows")).unwrap();
    fs::write(root.join(".github/workflows/ci.yml"), "name: ci\n").unwrap();
    git_add_and_commit(root, "pr change sensitive");

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);

    let report = evaluate_policy_check(Some("HEAD~1...HEAD"), None, None).unwrap();
    assert_eq!(report.policy_source, "synthesized");
    assert_eq!(
        report.mode, "enforce",
        "--pr synthesize must be enforce even when gate.mode=observe"
    );
    // CX2-P2: CI-safe defaults leave verification_must_pass / require_signed_entries off.
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule_id == "verification_must_pass"
                || v.rule_id == "require_signed_entries"),
        "CI-safe synthesize must not enable ledger-backed rules: {:?}",
        report.violations
    );
    // Git-only fail_on should still fire on sensitive path.
    assert!(
        !report.passed && report.violations.iter().any(|v| v.rule_id == "fail_on"),
        "expected fail_on from CI-safe defaults: {:?}",
        report.violations
    );

    let result = execute_policy_check(
        Some("HEAD~1...HEAD".into()),
        None,
        None,
        Some("json".into()),
    );
    assert!(
        result.is_err(),
        "synthesized --pr enforce must exit nonzero: {:?}",
        result.err()
    );
}

// ---------------------------------------------------------------------------
// Trusted path
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn trusted_policy_path_source__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    let trusted = root.join("org-policy.toml");
    fs::write(
        &trusted,
        r#"
preset = "observe"
[rules]
require_signed_entries = false
no_pending_tx = false
verification_must_pass = false
max_risk_without_adr = "off"
fail_on = "off"
"#,
    )
    .unwrap();

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(None, None, Some(trusted.as_path())).unwrap();
    assert_eq!(report.policy_source, "trusted-path");
    assert_eq!(report.mode, "observe");
    assert!(report.passed);
}

// ---------------------------------------------------------------------------
// Signing basis intact (DoD-5 integration-level)
// ---------------------------------------------------------------------------

#[test]
#[allow(non_snake_case)]
fn signing_basis_intact_v2_provenance_fields__slow() {
    // Document and assert the v2 signing basis (must not include policy/mode).
    use ledgerful::ledger::crypto::{
        LedgerSignInput, sign_ledger_entry_in_v2, verify_entry_signature,
    };
    let tmp = tempdir().unwrap();
    let keys = tmp.path().join("keys");
    fs::create_dir_all(&keys).unwrap();

    let input = LedgerSignInput {
        sig_version: 2,
        tx_id: "tx1".into(),
        category: "FEATURE".into(),
        summary: "summary".into(),
        reason: "reason".into(),
        committed_at: "2026-01-01T00:00:00Z".into(),
        entity: "src/x.rs".into(),
        change_type: "MODIFY".into(),
        entry_type: "IMPLEMENTATION".into(),
        author: "tester".into(),
        risk: String::new(),
        is_breaking: false,
        related_tickets: String::new(),
        origin: "LOCAL".into(),
        entity_normalized: "src/x.rs".into(),
    };
    let (sig, pk) = sign_ledger_entry_in_v2(&keys, &input).unwrap();
    assert!(verify_entry_signature(
        &input,
        sig.as_ref().unwrap(),
        pk.as_ref().unwrap(),
    ));
    // Policy config parse must not touch crypto.
    let _ = parse_policy_toml(
        r#"
preset = "enforce"
[rules]
fail_on = "high"
"#,
    )
    .unwrap();
}

// ---------------------------------------------------------------------------
// Deterministic violation ordering
// ---------------------------------------------------------------------------

#[test]
#[serial(env, cwd)]
#[allow(non_snake_case)]
fn violations_sorted_by_rule_id_file_message__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_green_repo(root);

    // Multiple violations: pending + bound failed verify.
    {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        let db_path = layout.state_subdir().join("ledger.db");
        let mut storage = StorageManager::init(db_path.as_std_path()).unwrap();
        storage
            .save_verification_run(
                &chrono::Utc::now().to_rfc3339(),
                Some("[]"),
                false,
                Some("tx-sort-fail"),
            )
            .unwrap();
        let config = Config::default();
        let mut tx_mgr = TransactionManager::new(&mut storage, root.to_path_buf(), config);
        let _ = tx_mgr
            .start_change(TransactionRequest {
                category: Category::Feature,
                entity: "a.rs".to_string(),
                ..Default::default()
            })
            .unwrap();
    }

    write_policy(
        root,
        r#"
preset = "enforce"
[rules]
require_signed_entries = false
no_pending_tx = true
verification_must_pass = true
max_risk_without_adr = "off"
fail_on = "off"
"#,
    );

    let _ni = non_interactive();
    let _guard = DirGuard::new(root);
    let report = evaluate_policy_check(None, None, None).unwrap();
    assert!(report.violations.len() >= 2);
    let mut sorted = report.violations.clone();
    sorted.sort_by(|a, b| {
        a.rule_id
            .cmp(&b.rule_id)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.message.cmp(&b.message))
    });
    assert_eq!(report.violations, sorted);
}

// ---------------------------------------------------------------------------
// Round-trip serde of PolicyCheckReport
// ---------------------------------------------------------------------------

#[test]
#[allow(non_snake_case)]
fn policy_check_report_roundtrip__slow() {
    let report = PolicyCheckReport {
        schema_version: 1,
        violations: vec![],
        passed: true,
        mode: "observe".into(),
        policy_source: "local".into(),
        notes: vec![],
        idle: false,
        evaluation: Default::default(),
        status: PolicyHeadline::Pass,
    };
    let json = serde_json::to_string(&report).unwrap();
    let back: PolicyCheckReport = serde_json::from_str(&json).unwrap();
    assert_eq!(report, back);
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(value.get("idle").is_none());
    assert_eq!(value["status"], "pass");

    // Non-empty notes round-trip too.
    let with_notes = PolicyCheckReport {
        notes: vec!["partial evaluation note".into()],
        ..report.clone()
    };
    let json2 = serde_json::to_string(&with_notes).unwrap();
    let back2: PolicyCheckReport = serde_json::from_str(&json2).unwrap();
    assert_eq!(with_notes, back2);
    assert!(json2.contains("\"notes\""));

    let with_idle = PolicyCheckReport {
        idle: true,
        notes: vec![VERIFICATION_MUST_PASS_IDLE_NOTE.to_string()],
        policy_source: "synthesized".into(),
        status: PolicyHeadline::Idle,
        ..report
    };
    let json3 = serde_json::to_string(&with_idle).unwrap();
    let back3: PolicyCheckReport = serde_json::from_str(&json3).unwrap();
    assert_eq!(with_idle, back3);
    assert!(json3.contains("\"idle\":true"));
    let value3: serde_json::Value = serde_json::from_str(&json3).unwrap();
    assert_eq!(value3["status"], "idle");

    let legacy = r#"{"schemaVersion":1,"violations":[],"passed":true,"mode":"observe","policySource":"local"}"#;
    let from_legacy: PolicyCheckReport = serde_json::from_str(legacy).unwrap();
    assert!(!from_legacy.idle);
    assert_eq!(from_legacy.status, PolicyHeadline::Idle);

    let live_fail = PolicyCheckReport {
        schema_version: POLICY_CHECK_SCHEMA_VERSION,
        violations: vec![PolicyViolation {
            rule_id: "no_pending_tx".into(),
            file: ".ledgerful/state/ledger.db".into(),
            line: None,
            message: "pending".into(),
            severity: "error".into(),
        }],
        passed: false,
        mode: "enforce".into(),
        policy_source: "local".into(),
        notes: vec![],
        idle: false,
        evaluation: Default::default(),
        status: PolicyHeadline::Fail,
    };
    let live_json = serde_json::to_string(&live_fail).unwrap();
    let live_back: PolicyCheckReport = serde_json::from_str(&live_json).unwrap();
    assert_eq!(live_fail, live_back);

    let legacy_fail = r#"{"schemaVersion":1,"violations":[{"ruleId":"no_pending_tx","file":".ledgerful/state/ledger.db","line":null,"message":"pending","severity":"error"}],"passed":false,"mode":"enforce","policySource":"local"}"#;
    let from_fail: PolicyCheckReport = serde_json::from_str(legacy_fail).unwrap();
    assert_eq!(from_fail.status, PolicyHeadline::Fail);
}

/// 0542: a missing or explicit `fail` status with violations cannot keep `passed: true`.
#[rstest::rstest]
#[case::missing_status("")]
#[case::explicit_fail(r#","status":"fail""#)]
fn policy_check_report_legacy_passed_true_with_violations_reads_failed(#[case] status: &str) {
    let violation = r#"{"ruleId":"no_pending_tx","file":".ledgerful/state/ledger.db","line":null,"message":"pending","severity":"error"}"#;
    let body = format!(
        r#"{{"schemaVersion":1,"violations":[{violation}],"passed":true,"mode":"enforce","policySource":"local"{status}}}"#
    );
    let parsed: PolicyCheckReport = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed.status, PolicyHeadline::Fail);
    assert!(!parsed.passed);
}
