#[cfg(feature = "sync")]
use ledgerful::state::storage::StorageManager;
#[cfg(feature = "sync")]
use ledgerful::sync::apply::apply;
#[cfg(feature = "sync")]
use ledgerful::sync::bundle::{Bundle, Entry, Manifest, Provenance};
#[cfg(feature = "sync")]
use ledgerful::sync::hlc::HLC;
#[cfg(feature = "sync")]
use rusqlite::Connection;
#[cfg(feature = "sync")]
use std::collections::HashMap;
#[cfg(feature = "sync")]
use tempfile::tempdir;

#[test]
#[cfg(feature = "sync")]
fn test_apply_inserts_new_entries() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");

    // Initialize storage (runs migrations)
    let _storage = StorageManager::init(&db_path).unwrap();
    let mut conn = Connection::open(&db_path).unwrap();

    let device_id = "device-1";
    let bundle_hlc = HLC {
        physical_ms: 1000,
        logical: 0,
        node_id: device_id.to_string(),
    };

    let entry = Entry {
        tx_id: "tx-1".to_string(),
        category: "FEATURE".to_string(),
        entry_type: "COMMIT".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "Test entry".to_string(),
        reason: "Testing sync".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: Some("trace-1".to_string()),
        signature: Some("sig-1".to_string()),
        public_key: Some("pub-1".to_string()),
        risk: None,
        verification_status: None,
        verification_basis: None,
        outcome_notes: None,
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: 1001,
            logical: 0,
            node_id: device_id.to_string(),
        },
    };

    let manifest = Manifest {
        version: 1,
        device_id: device_id.to_string(),
        bundle_hlc: bundle_hlc.clone(),
        manifest_sha256: "fake-sha".to_string(),
        entry_count: 1,
        entries: vec![entry.clone()],
        tombstones: vec![],
        provenance: Default::default(),
    };

    let bundle = Bundle {
        manifest,
        signature: [0u8; 64],
        device_pub: [0u8; 32],
    };

    let mut device_keys = HashMap::new();
    device_keys.insert(device_id.to_string(), [0u8; 32]);

    let result = apply(&bundle, &mut conn, &device_keys).expect("Apply should succeed");

    assert_eq!(result.inserted, 1);
    assert_eq!(result.total_entries, 1);

    // Verify entry in DB
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ledger_entries WHERE tx_id = 'tx-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

/// 0110: apply must update last_apply_hlc without clobbering local SoT device_id.
#[test]
#[cfg(feature = "sync")]
fn apply_updates_last_apply_hlc_preserves_local_device_id() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");
    let _storage = StorageManager::init(&db_path).unwrap();
    let mut conn = Connection::open(&db_path).unwrap();

    let local_id = "device-local-sot";
    conn.execute(
        "INSERT INTO sync_state (id, device_id) VALUES (1, ?1)",
        [local_id],
    )
    .unwrap();

    let remote_id = "device-remote-peer";
    let bundle_hlc = HLC {
        physical_ms: 2000,
        logical: 0,
        node_id: remote_id.to_string(),
    };
    let entry = Entry {
        tx_id: "tx-preserve-id".to_string(),
        category: "FEATURE".to_string(),
        entry_type: "COMMIT".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "Remote entry".to_string(),
        reason: "Apply identity isolation".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: None,
        signature: Some("sig".to_string()),
        public_key: Some("pub".to_string()),
        risk: None,
        verification_status: None,
        verification_basis: None,
        outcome_notes: None,
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: 2001,
            logical: 0,
            node_id: remote_id.to_string(),
        },
    };
    let manifest = Manifest {
        version: 1,
        device_id: remote_id.to_string(),
        bundle_hlc: bundle_hlc.clone(),
        manifest_sha256: "fake".to_string(),
        entry_count: 1,
        entries: vec![entry],
        tombstones: vec![],
        provenance: Default::default(),
    };
    let bundle = Bundle {
        manifest,
        signature: [0u8; 64],
        device_pub: [0u8; 32],
    };
    let mut device_keys = HashMap::new();
    device_keys.insert(remote_id.to_string(), [0u8; 32]);

    apply(&bundle, &mut conn, &device_keys).expect("apply");

    let (stored_id, last_apply): (String, Option<String>) = conn
        .query_row(
            "SELECT device_id, last_apply_hlc FROM sync_state WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        stored_id, local_id,
        "apply must not overwrite local SoT device_id with remote manifest id"
    );
    assert!(
        last_apply.is_some(),
        "apply should set last_apply_hlc when advancing"
    );
}

#[test]
#[cfg(feature = "sync")]
fn test_apply_idempotent() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");
    StorageManager::init(&db_path).unwrap();
    let mut conn = Connection::open(&db_path).unwrap();

    let device_id = "device-1";
    let entry = Entry {
        tx_id: "tx-1".to_string(),
        category: "FEATURE".to_string(),
        entry_type: "COMMIT".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "Test entry".to_string(),
        reason: "Testing sync".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: Some("trace-1".to_string()),
        signature: Some("sig-1".to_string()),
        public_key: Some("pub-1".to_string()),
        risk: None,
        verification_status: None,
        verification_basis: None,
        outcome_notes: None,
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: 1001,
            logical: 0,
            node_id: device_id.to_string(),
        },
    };

    let manifest = Manifest {
        version: 1,
        device_id: device_id.to_string(),
        bundle_hlc: HLC {
            physical_ms: 1000,
            logical: 0,
            node_id: device_id.to_string(),
        },
        manifest_sha256: "fake-sha".to_string(),
        entry_count: 1,
        entries: vec![entry.clone()],
        tombstones: vec![],
        provenance: Default::default(),
    };

    let bundle = Bundle {
        manifest,
        signature: [0u8; 64],
        device_pub: [0u8; 32],
    };

    let device_keys = HashMap::new();

    let result1 = apply(&bundle, &mut conn, &device_keys).expect("First apply should succeed");
    assert_eq!(result1.inserted, 1);

    let result2 = apply(&bundle, &mut conn, &device_keys).expect("Second apply should succeed");
    assert_eq!(result2.inserted, 0);
    assert_eq!(result2.skipped, 1);
}

#[test]
#[cfg(feature = "sync")]
fn test_apply_lww_resolution() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");
    StorageManager::init(&db_path).unwrap();
    let mut conn = Connection::open(&db_path).unwrap();

    let device_id = "device-1";
    let tx_id = "tx-shared";

    // 1. Initial entry
    let entry1 = Entry {
        tx_id: tx_id.to_string(),
        category: "FEATURE".to_string(),
        entry_type: "COMMIT".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "First summary".to_string(),
        reason: "First reason".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: None,
        signature: None,
        public_key: None,
        risk: None,
        verification_status: None,
        verification_basis: None,
        outcome_notes: None,
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: 1001,
            logical: 0,
            node_id: device_id.to_string(),
        },
    };

    let bundle1 = Bundle {
        manifest: Manifest {
            version: 1,
            device_id: device_id.to_string(),
            bundle_hlc: HLC {
                physical_ms: 1000,
                logical: 0,
                node_id: device_id.to_string(),
            },
            manifest_sha256: "fake-sha-1".to_string(),
            entry_count: 1,
            entries: vec![entry1],
            tombstones: vec![],
            provenance: Default::default(),
        },
        signature: [0u8; 64],
        device_pub: [0u8; 32],
    };

    apply(&bundle1, &mut conn, &HashMap::new()).unwrap();

    // 2. Later entry (higher HLC)
    let entry2 = Entry {
        tx_id: tx_id.to_string(),
        category: "FEATURE".to_string(),
        entry_type: "COMMIT".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "Updated summary".to_string(),
        reason: "Updated reason".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: None,
        signature: None,
        public_key: None,
        risk: None,
        verification_status: Some("PASSED".to_string()),
        verification_basis: None,
        outcome_notes: Some("Updated notes".to_string()),
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: 1002,
            logical: 0,
            node_id: device_id.to_string(),
        },
    };

    let bundle2 = Bundle {
        manifest: Manifest {
            version: 1,
            device_id: device_id.to_string(),
            bundle_hlc: HLC {
                physical_ms: 1005,
                logical: 0,
                node_id: device_id.to_string(),
            },
            manifest_sha256: "fake-sha-2".to_string(),
            entry_count: 1,
            entries: vec![entry2],
            tombstones: vec![],
            provenance: Default::default(),
        },
        signature: [0u8; 64],
        device_pub: [0u8; 32],
    };

    let report = apply(&bundle2, &mut conn, &HashMap::new()).unwrap();
    assert_eq!(report.updated, 1);

    // Verify summary is NOT updated (immutable), but status is updated
    let (summary, status, notes): (String, Option<String>, Option<String>) = conn.query_row(
        "SELECT summary, verification_status, outcome_notes FROM ledger_entries WHERE tx_id = ?1",
        [tx_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!(summary, "First summary");
    assert_eq!(status, Some("PASSED".to_string()));
    assert_eq!(notes, Some("Updated notes".to_string()));

    // 3. Stale entry (lower HLC)
    let entry3 = Entry {
        tx_id: tx_id.to_string(),
        category: "FEATURE".to_string(),
        entry_type: "COMMIT".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "Stale summary".to_string(),
        reason: "Stale reason".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: None,
        signature: None,
        public_key: None,
        risk: None,
        verification_status: None,
        verification_basis: None,
        outcome_notes: None,
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: 999,
            logical: 0,
            node_id: device_id.to_string(),
        },
    };

    let bundle3 = Bundle {
        manifest: Manifest {
            version: 1,
            device_id: device_id.to_string(),
            bundle_hlc: HLC {
                physical_ms: 1010,
                logical: 0,
                node_id: device_id.to_string(),
            },
            manifest_sha256: "fake-sha-3".to_string(),
            entry_count: 1,
            entries: vec![entry3],
            tombstones: vec![],
            provenance: Default::default(),
        },
        signature: [0u8; 64],
        device_pub: [0u8; 32],
    };

    let report3 = apply(&bundle3, &mut conn, &HashMap::new()).unwrap();
    assert_eq!(report3.skipped, 1);

    // Verify summary is NOT updated
    let summary2: String = conn
        .query_row(
            "SELECT summary FROM ledger_entries WHERE tx_id = ?1",
            [tx_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(summary2, "First summary");
}

#[test]
#[cfg(feature = "sync")]
fn test_apply_tombstone_marks_transaction_rolled_back() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");
    StorageManager::init(&db_path).unwrap();
    let mut conn = Connection::open(&db_path).unwrap();

    let device_id = "device-1";
    let tx_id = "tx-to-be-rolled-back";

    // 1. Insert entry
    let entry = Entry {
        tx_id: tx_id.to_string(),
        category: "FEATURE".to_string(),
        entry_type: "COMMIT".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "Normal entry".to_string(),
        reason: "Reason".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: None,
        signature: None,
        public_key: None,
        risk: None,
        verification_status: None,
        verification_basis: None,
        outcome_notes: None,
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: 1001,
            logical: 0,
            node_id: device_id.to_string(),
        },
    };

    apply(
        &Bundle {
            manifest: Manifest {
                version: 1,
                device_id: device_id.to_string(),
                bundle_hlc: HLC {
                    physical_ms: 1000,
                    logical: 0,
                    node_id: device_id.to_string(),
                },
                manifest_sha256: "sha-1".to_string(),
                entry_count: 1,
                entries: vec![entry],
                tombstones: vec![],
                provenance: Default::default(),
            },
            signature: [0u8; 64],
            device_pub: [0u8; 32],
        },
        &mut conn,
        &HashMap::new(),
    )
    .unwrap();

    // 2. Apply tombstone
    let tombstone = ledgerful::sync::bundle::Tombstone {
        tx_id: tx_id.to_string(),
        tombstone_hlc: HLC {
            physical_ms: 1002,
            logical: 0,
            node_id: device_id.to_string(),
        },
        reason: "User rollback".to_string(),
    };

    apply(
        &Bundle {
            manifest: Manifest {
                version: 1,
                device_id: device_id.to_string(),
                bundle_hlc: HLC {
                    physical_ms: 1005,
                    logical: 0,
                    node_id: device_id.to_string(),
                },
                manifest_sha256: "sha-2".to_string(),
                entry_count: 0,
                entries: vec![],
                tombstones: vec![tombstone],
                provenance: Default::default(),
            },
            signature: [0u8; 64],
            device_pub: [0u8; 32],
        },
        &mut conn,
        &HashMap::new(),
    )
    .unwrap();

    // 3. Verify status
    let status: String = conn
        .query_row(
            "SELECT verification_status FROM ledger_entries WHERE tx_id = ?1",
            [tx_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "ROLLED_BACK");
}

/// An entry as another device sends it.
#[cfg(feature = "sync")]
fn sent_entry(signature: &str, hlc_ms: u64) -> Entry {
    Entry {
        tx_id: "tx-sent".to_string(),
        category: "FEATURE".to_string(),
        entry_type: "IMPLEMENTATION".to_string(),
        entity: "src/lib.rs".to_string(),
        entity_normalized: "src/lib.rs".to_string(),
        change_type: "MODIFY".to_string(),
        summary: "Sent entry".to_string(),
        reason: "Testing provenance".to_string(),
        is_breaking: false,
        committed_at: chrono::Utc::now(),
        origin: "LOCAL".to_string(),
        trace_id: None,
        signature: Some(signature.to_string()),
        public_key: Some("pub".to_string()),
        risk: None,
        verification_status: None,
        verification_basis: None,
        outcome_notes: None,
        related_tickets: None,
        entry_hlc: HLC {
            physical_ms: hlc_ms,
            logical: 0,
            node_id: "device-1".to_string(),
        },
    }
}

/// A bundle of one entry. `None` is a bundle of an older sender.
#[cfg(feature = "sync")]
fn sent_bundle(entry: Entry, provenance: Option<(&str, u32)>) -> Bundle {
    let provenance = provenance
        .map(|(author, sig_version)| {
            (
                entry.tx_id.clone(),
                Provenance {
                    author: author.to_string(),
                    sig_version,
                },
            )
        })
        .into_iter()
        .collect();
    Bundle {
        manifest: Manifest {
            version: 1,
            device_id: "device-1".to_string(),
            bundle_hlc: entry.entry_hlc.clone(),
            manifest_sha256: "fake-sha".to_string(),
            entry_count: 1,
            entries: vec![entry],
            tombstones: vec![],
            provenance,
        },
        signature: [0u8; 64],
        device_pub: [0u8; 32],
    }
}

#[cfg(feature = "sync")]
fn stored_provenance(conn: &Connection) -> (String, u32, String) {
    conn.query_row(
        "SELECT author, sig_version, entry_hlc FROM ledger_entries WHERE tx_id = 'tx-sent'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}

#[cfg(feature = "sync")]
fn apply_db(dir: &std::path::Path) -> Connection {
    let db_path = dir.join("ledger.db");
    StorageManager::init(&db_path).unwrap();
    Connection::open(&db_path).unwrap()
}

#[test]
#[cfg(feature = "sync")]
fn apply_repairs_a_row_of_an_older_sender_also_when_not_newer() {
    let dir = tempdir().unwrap();
    let mut conn = apply_db(dir.path());
    let keys = HashMap::new();

    let old = sent_bundle(sent_entry("sig", 2000), None);
    apply(&old, &mut conn, &keys).unwrap();
    let (author, sig_version, entry_hlc) = stored_provenance(&conn);
    assert_eq!((author.as_str(), sig_version), ("unknown", 1));

    let again = sent_bundle(sent_entry("sig", 1000), Some(("Ada", 2)));
    let report = apply(&again, &mut conn, &keys).unwrap();
    assert_eq!((report.repaired, report.updated, report.skipped), (1, 1, 0));
    assert_eq!(
        stored_provenance(&conn),
        ("Ada".to_string(), 2, entry_hlc),
        "only the two columns change"
    );

    let report = apply(&again, &mut conn, &keys).unwrap();
    assert_eq!((report.repaired, report.skipped), (0, 1));
}

#[test]
#[cfg(feature = "sync")]
fn apply_repair_keeps_a_known_author_and_another_signature() {
    let dir = tempdir().unwrap();
    let mut conn = apply_db(dir.path());
    let keys = HashMap::new();

    apply(
        &sent_bundle(sent_entry("sig", 2000), None),
        &mut conn,
        &keys,
    )
    .unwrap();
    let other = sent_bundle(sent_entry("other-sig", 1000), Some(("Eve", 2)));
    assert_eq!(apply(&other, &mut conn, &keys).unwrap().repaired, 0);
    assert_eq!(stored_provenance(&conn).0, "unknown");

    let first = sent_bundle(sent_entry("sig", 1000), Some(("Ada", 2)));
    assert_eq!(apply(&first, &mut conn, &keys).unwrap().repaired, 1);
    let second = sent_bundle(sent_entry("sig", 3000), Some(("Eve", 2)));
    assert_eq!(apply(&second, &mut conn, &keys).unwrap().repaired, 0);
    assert_eq!(stored_provenance(&conn).0, "Ada");
}

#[test]
#[cfg(feature = "sync")]
fn apply_does_not_store_provenance_that_it_cannot_accept() {
    let dir = tempdir().unwrap();
    let mut conn = apply_db(dir.path());
    let keys = HashMap::new();
    let long = "a".repeat(2000);

    for (author, sig_version) in [("Ada", 3), ("Ada", 0), ("A\u{7}da", 2), (long.as_str(), 2)] {
        let bundle = sent_bundle(sent_entry("sig", 1000), Some((author, sig_version)));
        let report = apply(&bundle, &mut conn, &keys).unwrap();
        assert_eq!((report.inserted, report.skipped), (0, 1));
        assert_eq!(report.errors.len(), 1);
    }

    // A name for an entry that is not in the bundle does nothing.
    let mut bundle = sent_bundle(sent_entry("sig", 1000), None);
    bundle.manifest.provenance.insert(
        "tx-absent".to_string(),
        Provenance {
            author: "Ada".to_string(),
            sig_version: 2,
        },
    );
    let report = apply(&bundle, &mut conn, &keys).unwrap();
    assert_eq!((report.inserted, report.repaired), (1, 0));
    assert!(report.errors.is_empty());
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM ledger_entries", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}
