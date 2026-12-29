//! 0841: `verify --signatures` on a store that took its entries by team sync.

use ledgerful::config::model::Config;
use ledgerful::ledger::*;
use ledgerful::state::storage::StorageManager;
use ledgerful::sync::apply::apply;
use ledgerful::sync::bundle::Bundle;
use ledgerful::sync::extract::extract;
use rusqlite::Connection;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::{TempDir, tempdir};

const DEVICE: &str = "device-a";

/// The stored columns that a signature covers, and `entity_normalized`.
const SIGNED_COLUMNS: &str = "SELECT json_array(tx_id, category, summary, reason, committed_at,
        entity, entity_normalized, change_type, entry_type, author, risk, is_breaking,
        related_tickets, signature, public_key, sig_version)
    FROM ledger_entries ORDER BY tx_id";

fn database(root: &Path) -> Connection {
    Connection::open(root.join(".ledgerful/state/ledger.db")).unwrap()
}

fn store() -> TempDir {
    let dir = tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    fs::create_dir_all(dir.path().join(".ledgerful/state")).unwrap();
    StorageManager::init(&dir.path().join(".ledgerful/state/ledger.db")).unwrap();
    dir
}

/// Signed entries with a value in every signed field.
fn commit_entries(root: &Path, count: usize) {
    let mut storage = StorageManager::init(&root.join(".ledgerful/state/ledger.db")).unwrap();
    let mut manager = TransactionManager::new(&mut storage, root.to_path_buf(), Config::default());
    fs::create_dir_all(root.join("src")).unwrap();
    for index in 0..count {
        let entity = format!("src/File_{index}.rs");
        fs::write(root.join(&entity), "").unwrap();
        manager
            .atomic_change(
                TransactionRequest {
                    category: Category::Bugfix,
                    entity,
                    ..Default::default()
                },
                CommitRequest {
                    change_type: ChangeType::Deprecate,
                    summary: format!("Summary {index} \u{e9}\nsecond line"),
                    reason: "Why\twith a tab".to_string(),
                    is_breaking: true,
                    risk: Some("HIGH".to_string()),
                    related_tickets: Some("ABC-1, ABC-2".to_string()),
                    ..Default::default()
                },
                false,
            )
            .expect("commit");
    }
}

fn signed_columns(root: &Path) -> Vec<String> {
    let conn = database(root);
    let mut statement = conn.prepare(SIGNED_COLUMNS).unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn sent(count: usize) -> (TempDir, Bundle) {
    let sender = store();
    commit_entries(sender.path(), count);
    let key = ed25519_dalek::SigningKey::generate(&mut rand::rng());
    let extracted = extract(&sender.path().join(".ledgerful"), DEVICE, &key, 100).unwrap();
    // Read back what the other device reads.
    let keys = HashMap::from([(DEVICE.to_string(), key.verifying_key().to_bytes())]);
    let bundle = Bundle::parse(&extracted.zip_bytes, &keys).unwrap();
    (sender, bundle)
}

fn receive(bundle: &Bundle) -> TempDir {
    let receiver = store();
    let mut conn = database(receiver.path());
    let report = apply(bundle, &mut conn, &HashMap::new()).unwrap();
    assert_eq!(report.inserted, bundle.manifest.entries.len());
    receiver
}

fn change(root: &Path, sql: &str) {
    assert_eq!(database(root).execute(sql, []).unwrap(), 1, "{sql}");
}

fn run(root: &Path, extra: &[&str]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(["verify", "--signatures"])
        .args(extra)
        .current_dir(root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_STATE_DIR")
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn json(root: &Path, extra: &[&str]) -> (Option<i32>, serde_json::Value) {
    let mut args = vec!["--json"];
    args.extend_from_slice(extra);
    let (code, stdout, stderr) = run(root, &args);
    let value =
        serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("{error}: {stdout} {stderr}"));
    (code, value)
}

#[test]
fn synced_entries_arrive_with_every_signed_field_and_are_checked() {
    let (sender, bundle) = sent(2);
    let receiver = receive(&bundle);
    assert_eq!(
        signed_columns(receiver.path()),
        signed_columns(sender.path())
    );

    let (code, stdout, stderr) = run(receiver.path(), &[]);
    assert_eq!(code, Some(0), "{stdout} {stderr}");
    assert!(
        stdout.contains("2 valid, 0 invalid, 0 skipped, 0 federated-skip."),
        "{stdout}"
    );
    assert!(
        stdout.contains("All signature validations passed successfully!"),
        "{stdout}"
    );

    let (code, value) = json(receiver.path(), &[]);
    assert_eq!(code, Some(0), "{value}");
    assert_eq!(value["signatures"]["valid"], 2, "{value}");
    assert_eq!(value["signatures"]["federatedSkip"], 0, "{value}");
    assert_eq!(
        value["signatures"]["otherOrigins"]["verified"], 2,
        "{value}"
    );
    assert_eq!(value["signatures"]["trust"]["unknownKey"], 0, "{value}");
}

#[test]
fn a_changed_synced_entry_fails_and_names_the_device() {
    let (_sender, bundle) = sent(2);
    let receiver = receive(&bundle);
    let tx_id = bundle.manifest.entries[0].tx_id.clone();
    change(
        receiver.path(),
        &format!("UPDATE ledger_entries SET summary = 'edited' WHERE tx_id = '{tx_id}'"),
    );
    let short: String = tx_id.chars().take(8).collect();

    for extra in [&[][..], &["--chain"][..]] {
        let (code, stdout, stderr) = run(receiver.path(), extra);
        assert_eq!(code, Some(1), "{extra:?}: {stdout} {stderr}");
        assert!(
            stderr.contains(&format!(
                "TX {short} signature verification FAILED! It came by sync from device {DEVICE}; this machine cannot sign it again."
            )),
            "{extra:?}: {stderr}"
        );
        assert!(
            !stdout.contains("All signature validations passed"),
            "{extra:?}: {stdout}"
        );

        let (code, value) = json(receiver.path(), extra);
        assert_eq!(code, Some(1), "{extra:?}: {value}");
        assert_eq!(value["ok"], false, "{value}");
        assert_eq!(value["signatures"]["invalid"], 1, "{value}");
        assert_eq!(value["signatures"]["otherOrigins"]["damaged"], 1, "{value}");
        assert_eq!(
            value["signatures"]["otherOrigins"]["damagedSamples"][0],
            serde_json::json!({ "txId": tx_id, "device": DEVICE }),
            "{value}"
        );
    }
}

/// The command that the installed Git hooks run.
fn status(root: &Path) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args([
            "ledger",
            "status",
            "--compact",
            "--exit-code",
            "--verify-signatures",
        ])
        .current_dir(root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_STATE_DIR")
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Nobody here can repair a synced entry, so the hooks must not stop on one.
#[test]
fn ledger_status_names_a_damaged_synced_entry_and_passes() {
    let (_sender, bundle) = sent(1);
    let receiver = receive(&bundle);
    change(
        receiver.path(),
        "UPDATE ledger_entries SET summary = 'edited'",
    );

    let (code, stdout, stderr) = status(receiver.path());
    assert_eq!(code, Some(0), "{stdout} {stderr}");
    assert!(
        stderr.contains("It came by sync from device device-a"),
        "{stderr}"
    );
    assert!(
        stdout.contains("1 synced entry is damaged. This does not stop the command; run `ledgerful verify --signatures` for the full check."),
        "{stdout}"
    );
    assert!(
        !stdout.contains("All signature validations passed"),
        "{stdout}"
    );
}

#[test]
fn ledger_status_still_fails_on_a_damaged_local_entry() {
    let (_sender, bundle) = sent(1);
    let receiver = receive(&bundle);
    commit_entries(receiver.path(), 1);
    // Both the synced entry and the local one.
    assert_eq!(
        database(receiver.path())
            .execute("UPDATE ledger_entries SET summary = 'edited'", [])
            .unwrap(),
        2
    );

    let local: String = database(receiver.path())
        .query_row(
            "SELECT tx_id FROM ledger_entries WHERE origin = 'LOCAL'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let short: String = local.chars().take(8).collect();

    let (code, stdout, stderr) = status(receiver.path());
    assert_eq!(code, Some(1), "{stdout} {stderr}");
    assert!(
        stderr.contains(&format!("TX {short} signature verification FAILED!")),
        "{stderr}"
    );
    assert!(!stdout.contains("does not stop the command"), "{stdout}");
}

#[test]
fn entries_that_cannot_be_checked_are_counted_and_do_not_fail() {
    let (_sender, mut bundle) = sent(4);
    // An older sender: no author and no signature version.
    bundle.manifest.provenance.clear();
    let receiver = receive(&bundle);
    let entries = &bundle.manifest.entries;
    change(
        receiver.path(),
        &format!(
            "UPDATE ledger_entries SET origin = 'SIBLING', signature = NULL, public_key = NULL
             WHERE tx_id = '{}'",
            entries[0].tx_id
        ),
    );
    change(
        receiver.path(),
        &format!(
            "UPDATE ledger_entries SET signature = NULL WHERE tx_id = '{}'",
            entries[1].tx_id
        ),
    );
    change(
        receiver.path(),
        &format!(
            "UPDATE ledger_entries SET origin = 'FEDERATED' WHERE tx_id = '{}'",
            entries[2].tx_id
        ),
    );
    let line = "4 entries were not checked: 1 copied from a linked project without a signature, 1 synced without a signature, 1 synced from an older release that did not keep the author, 1 of another origin.";

    let (code, stdout, stderr) = run(receiver.path(), &[]);
    assert_eq!(code, Some(0), "{stdout} {stderr}");
    assert!(
        stdout.contains(&format!("{line} No invalid signature was found.")),
        "{stdout}"
    );
    assert!(
        !stdout.contains("All signature validations passed"),
        "{stdout}"
    );
    assert!(!stderr.contains("FAILED"), "{stderr}");

    let (code, stdout, stderr) = run(receiver.path(), &["--chain"]);
    assert_eq!(code, Some(0), "{stdout} {stderr}");
    assert!(stdout.contains(line), "{stdout}");

    let (code, value) = json(receiver.path(), &[]);
    assert_eq!(code, Some(0), "{value}");
    assert_eq!(value["signatures"]["federatedSkip"], 4, "{value}");
    assert_eq!(
        value["signatures"]["otherOrigins"]["notChecked"],
        serde_json::json!({
            "unsigned": 1,
            "authorNotKept": 1,
            "linkedProject": 1,
            "otherOrigin": 1
        }),
        "{value}"
    );
}

#[test]
fn a_local_ledger_has_no_field_for_other_origins() {
    let local = store();
    commit_entries(local.path(), 1);
    let (_, value) = json(local.path(), &[]);
    assert!(value["signatures"].get("otherOrigins").is_none(), "{value}");
}
