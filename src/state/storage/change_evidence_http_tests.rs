use super::*;
use crate::change_evidence::opaque::AttestationEvidence;
use crate::commands::baseline::identity::{BASELINE_SCHEMA, PAYLOAD_KIND, canonical_identity_json};
use crate::commands::baseline::{
    BaselineIdentity, BaselineScope, EdgeCoverage, FileEdgeSet, InputCompleteness,
    canonical_set_json,
};
use crate::state::migrations::get_migrations;
use crate::state::storage::baselines::compute_payload_digest;
use crate::state::storage::change_evidence::writes::{
    VerifiedBaseline, content_digest, read_baseline,
};
use crate::state::storage::change_evidence::{
    EvidenceStorageError, ExactPreparedKey,
    attestation::{MAX_ATTESTATION_ENVELOPE_BYTES, encode_attestation, opaque_attestation_digest},
    resolve_or_provision_write_tx,
};
use chrono::{DateTime, Utc};
use gix::ObjectId;
use rusqlite::{Connection, TransactionBehavior, params};
use uuid::Uuid;

const BASE: &str = "1111111111111111111111111111111111111111";
const HEAD: &str = "2222222222222222222222222222222222222222";
const TREE: &str = "3333333333333333333333333333333333333333";
const OTHER_TREE: &str = "4444444444444444444444444444444444444444";
const GUARD: [u8; 32] = [8; 32];
const TIME: &str = "2026-11-23T00:00:00Z";

fn oid(hex: &str) -> ObjectId {
    ObjectId::from_hex(hex.as_bytes()).unwrap()
}

fn parse_time(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .unwrap()
        .with_timezone(&Utc)
}

fn identity(head: &str) -> BaselineIdentity {
    BaselineIdentity {
        baseline_schema: BASELINE_SCHEMA,
        payload_kind: PAYLOAD_KIND.to_string(),
        scope: BaselineScope::repo(),
        parser_version: "1".to_string(),
        edge_sources: vec!["native".to_string()],
        ledgerful_version: "0.2.25 (abcdef0)".to_string(),
        index_head_hash: Some(head.to_string()),
        input_digest: content_digest("fixture inputs"),
        input_completeness: InputCompleteness::complete(),
    }
}

fn migrated() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    get_migrations().to_latest(&mut conn).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn
}

fn insert_baseline_row(conn: &Connection, name: &str, identity: &BaselineIdentity) -> String {
    let set = FileEdgeSet {
        identity: identity.clone(),
        coverage: EdgeCoverage::default(),
        edges: Vec::new(),
    };
    let (identity_json, payload_json) = canonical_set_json(&set).unwrap();
    let digest = compute_payload_digest(&identity_json, &payload_json);
    conn.execute(
        "INSERT INTO analysis_baselines
         (name,baseline_schema,payload_kind,identity_json,payload_json,payload_digest,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            name,
            BASELINE_SCHEMA,
            PAYLOAD_KIND,
            identity_json,
            payload_json,
            digest,
            TIME
        ],
    )
    .unwrap();
    digest
}

fn read_verified(conn: &Connection, name: &str) -> VerifiedBaseline {
    let tx = conn.unchecked_transaction().unwrap();
    let baseline = read_baseline(&tx, &GUARD, name).unwrap();
    tx.commit().unwrap();
    baseline
}

fn provision_scope(conn: &mut Connection) -> Uuid {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let scope = resolve_or_provision_write_tx(&tx, &GUARD, TIME).unwrap();
    tx.commit().unwrap();
    scope
}

fn insert_name(conn: &Connection, scope: &str, name: &str) {
    conn.execute(
        "INSERT INTO change_evidence_names(repo_scope,baseline_name) VALUES (?1,?2)",
        params![scope, name],
    )
    .unwrap();
}

fn insert_attestation(
    conn: &Connection,
    scope: &str,
    name: &str,
    baseline_digest: &str,
    version: i64,
    input_identity_json: &str,
    attestation_digest: &str,
) {
    conn.execute(
        "INSERT INTO change_evidence_attestations
         (repo_scope,base,baseline_name,baseline_digest,attestation_version,
          input_identity_json,attestation_digest,observed_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            scope,
            BASE,
            name,
            baseline_digest,
            version,
            input_identity_json,
            attestation_digest,
            TIME
        ],
    )
    .unwrap();
}

fn opaque_at(base: &str, tree: &str, count: usize, commitment: [u8; 32]) -> AttestationEvidence {
    AttestationEvidence::Opaque {
        base: oid(base),
        tree: oid(tree),
        count,
        commitment,
    }
}

#[test]
fn http_attestation_reader_accepts_v1_and_verified_v2_and_rejects_tamper() {
    let mut conn = migrated();
    let mut payload_digests = Vec::new();
    for (name, identity) in [
        ("fixture", identity(BASE)),
        ("opaque", identity(BASE)),
        ("near-cap", {
            let mut padded = identity(BASE);
            let base_len = canonical_identity_json(&padded).unwrap().len();
            padded.ledgerful_version = format!(
                "{}{}",
                padded.ledgerful_version,
                "a".repeat(16_300usize - base_len)
            );
            padded
        }),
        ("tampered-json", identity(BASE)),
        ("tampered-digest", identity(BASE)),
        ("tampered-version", identity(BASE)),
        ("oversized", identity(BASE)),
    ] {
        payload_digests.push((name, insert_baseline_row(&conn, name, &identity)));
    }
    let scope = provision_scope(&mut conn);
    let scope_key = scope.to_string();
    let by_name = |name: &str| -> &str {
        payload_digests
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .unwrap()
            .1
            .as_str()
    };

    for (name, _) in &payload_digests {
        insert_name(&conn, &scope_key, name);
    }

    let fixture = read_verified(&conn, "fixture");
    let ordinary_input = encode_attestation(&fixture, &AttestationEvidence::Ordinary).unwrap();
    insert_attestation(
        &conn,
        &scope_key,
        "fixture",
        by_name("fixture"),
        ordinary_input.0,
        &ordinary_input.1,
        &ordinary_input.2,
    );
    assert_eq!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "fixture",
            by_name("fixture"),
            &fixture,
            &AttestationEvidence::Ordinary
        )
        .unwrap(),
        Some(parse_time(TIME))
    );
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);
    assert!(matches!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "fixture",
            by_name("fixture"),
            &fixture,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));

    let opaque = read_verified(&conn, "opaque");
    let (version, json, digest) = encode_attestation(&opaque, &evidence).unwrap();
    insert_attestation(
        &conn,
        &scope_key,
        "opaque",
        by_name("opaque"),
        version,
        &json,
        &digest,
    );
    assert_eq!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "opaque",
            by_name("opaque"),
            &opaque,
            &evidence
        )
        .unwrap(),
        Some(parse_time(TIME))
    );
    assert!(matches!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "opaque",
            by_name("opaque"),
            &opaque,
            &AttestationEvidence::Ordinary
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "opaque",
            by_name("opaque"),
            &opaque,
            &opaque_at(BASE, OTHER_TREE, 1, [7; 32])
        ),
        Err(EvidenceStorageError::Corrupt)
    ));

    // A near-cap identity envelope above the old 16 KiB bound is accepted.
    let near_cap = read_verified(&conn, "near-cap");
    let (version, near_json, near_digest) = encode_attestation(&near_cap, &evidence).unwrap();
    assert!(near_json.len() > 16 * 1024);
    assert!(near_json.len() <= MAX_ATTESTATION_ENVELOPE_BYTES);
    insert_attestation(
        &conn,
        &scope_key,
        "near-cap",
        by_name("near-cap"),
        version,
        &near_json,
        &near_digest,
    );
    assert_eq!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "near-cap",
            by_name("near-cap"),
            &near_cap,
            &evidence
        )
        .unwrap(),
        Some(parse_time(TIME))
    );

    // Tampered stored rows are rejected.
    let tampered_json = format!(" {json}");
    insert_attestation(
        &conn,
        &scope_key,
        "tampered-json",
        by_name("tampered-json"),
        2,
        &tampered_json,
        &opaque_attestation_digest(&tampered_json),
    );
    let tampered_baseline = read_verified(&conn, "tampered-json");
    assert!(matches!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "tampered-json",
            by_name("tampered-json"),
            &tampered_baseline,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    insert_attestation(
        &conn,
        &scope_key,
        "tampered-digest",
        by_name("tampered-digest"),
        2,
        &json,
        &format!("blake3:{}", "0".repeat(64)),
    );
    let digest_baseline = read_verified(&conn, "tampered-digest");
    assert!(matches!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "tampered-digest",
            by_name("tampered-digest"),
            &digest_baseline,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    insert_attestation(
        &conn,
        &scope_key,
        "tampered-version",
        by_name("tampered-version"),
        3,
        &json,
        &digest,
    );
    let version_baseline = read_verified(&conn, "tampered-version");
    assert!(matches!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "tampered-version",
            by_name("tampered-version"),
            &version_baseline,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    let oversized = format!("{json}{}", " ".repeat(MAX_ATTESTATION_ENVELOPE_BYTES + 1));
    insert_attestation(
        &conn,
        &scope_key,
        "oversized",
        by_name("oversized"),
        2,
        &oversized,
        &format!("blake3:{}", "0".repeat(64)),
    );
    let oversized_baseline = read_verified(&conn, "oversized");
    assert!(matches!(
        read_attested_time(
            &conn,
            &scope_key,
            BASE,
            "oversized",
            by_name("oversized"),
            &oversized_baseline,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
}

#[test]
fn http_selection_and_candidates_require_matching_expected_evidence() {
    // Ordinary v1 row: accepted only for the ordinary expectation.
    let mut conn = migrated();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let scope = resolve_or_provision_write_tx(&tx, &GUARD, TIME).unwrap();
    let scope_key = scope.to_string();
    let digest = insert_baseline_row(&tx, "fixture", &identity(BASE));
    insert_name(&tx, &scope_key, "fixture");
    let baseline = read_baseline(&tx, &GUARD, "fixture").unwrap();
    let (version, input, stored_digest) =
        encode_attestation(&baseline, &AttestationEvidence::Ordinary).unwrap();
    insert_attestation(
        &tx,
        &scope_key,
        "fixture",
        &digest,
        version,
        &input,
        &stored_digest,
    );
    let key = ExactPreparedKey::new(HEAD, BASE, "fixture", &digest).unwrap();
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);
    assert!(matches!(
        selection_in_tx(&tx, &GUARD, scope, &key, &AttestationEvidence::Ordinary),
        Ok(SelectionMetadata::Eligible)
    ));
    assert!(matches!(
        selection_in_tx(&tx, &GUARD, scope, &key, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));
    let page = candidates_in_tx(
        &tx,
        &GUARD,
        scope,
        HEAD,
        BASE,
        &AttestationEvidence::Ordinary,
    )
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.complete);
    assert!(matches!(
        candidates_in_tx(&tx, &GUARD, scope, HEAD, BASE, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));
    tx.commit().unwrap();

    // Verified v2 row: accepted only for matching opaque evidence.
    let mut conn = migrated();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let scope = resolve_or_provision_write_tx(&tx, &GUARD, TIME).unwrap();
    let scope_key = scope.to_string();
    let digest = insert_baseline_row(&tx, "fixture", &identity(BASE));
    insert_name(&tx, &scope_key, "fixture");
    let baseline = read_baseline(&tx, &GUARD, "fixture").unwrap();
    let (version, input, stored_digest) = encode_attestation(&baseline, &evidence).unwrap();
    insert_attestation(
        &tx,
        &scope_key,
        "fixture",
        &digest,
        version,
        &input,
        &stored_digest,
    );
    let tampered_digest = insert_baseline_row(&tx, "tampered", &identity(BASE));
    insert_name(&tx, &scope_key, "tampered");
    let tampered_baseline = read_baseline(&tx, &GUARD, "tampered").unwrap();
    let absent_digest = insert_baseline_row(&tx, "absent", &identity(BASE));
    insert_name(&tx, &scope_key, "absent");

    let key = ExactPreparedKey::new(HEAD, BASE, "fixture", &digest).unwrap();
    assert!(matches!(
        selection_in_tx(&tx, &GUARD, scope, &key, &evidence),
        Ok(SelectionMetadata::Eligible)
    ));
    assert!(matches!(
        selection_in_tx(
            &tx,
            &GUARD,
            scope,
            &key,
            &opaque_at(BASE, OTHER_TREE, 1, [7; 32])
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        selection_in_tx(&tx, &GUARD, scope, &key, &AttestationEvidence::Ordinary),
        Err(EvidenceStorageError::Corrupt)
    ));
    let page = candidates_in_tx(&tx, &GUARD, scope, HEAD, BASE, &evidence).unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.complete);
    assert!(matches!(
        candidates_in_tx(
            &tx,
            &GUARD,
            scope,
            HEAD,
            BASE,
            &opaque_at(BASE, OTHER_TREE, 1, [7; 32])
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        candidates_in_tx(
            &tx,
            &GUARD,
            scope,
            HEAD,
            BASE,
            &AttestationEvidence::Ordinary
        ),
        Err(EvidenceStorageError::Corrupt)
    ));

    let absent_key = ExactPreparedKey::new(HEAD, BASE, "absent", &absent_digest).unwrap();
    assert!(matches!(
        selection_in_tx(&tx, &GUARD, scope, &absent_key, &evidence),
        Ok(SelectionMetadata::Unavailable(
            BaselineVerdict::BaselineUnattested
        ))
    ));
    assert!(matches!(
        selection_in_tx(
            &tx,
            &GUARD,
            scope,
            &absent_key,
            &AttestationEvidence::Ordinary
        ),
        Ok(SelectionMetadata::Unavailable(
            BaselineVerdict::BaselineUnattested
        ))
    ));
    let (_, tampered_input, _) = encode_attestation(&tampered_baseline, &evidence).unwrap();
    let altered = format!(" {tampered_input}");
    insert_attestation(
        &tx,
        &scope_key,
        "tampered",
        &tampered_digest,
        2,
        &altered,
        &opaque_attestation_digest(&altered),
    );
    let tampered_key = ExactPreparedKey::new(HEAD, BASE, "tampered", &tampered_digest).unwrap();
    assert!(matches!(
        selection_in_tx(&tx, &GUARD, scope, &tampered_key, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));
    tx.commit().unwrap();
}
