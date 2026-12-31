use super::*;
use crate::change_evidence::opaque::AttestationEvidence;
#[cfg(any(windows, target_os = "linux"))]
use crate::change_evidence::pack_store::{Observation, baseline_producer};
use crate::commands::baseline::identity::{BASELINE_SCHEMA, PAYLOAD_KIND};
use crate::commands::baseline::{
    BaselineIdentity, BaselineScope, EdgeCoverage, FileEdgeSet, InputCompleteness,
    canonical_set_json,
};
#[cfg(any(windows, target_os = "linux"))]
use crate::state::layout::Layout;
use crate::state::migrations::{get_migrations, get_migrations_count};
use crate::state::storage::baselines::compute_payload_digest;
use crate::state::storage::change_evidence::writes::prepared::{
    GitPartialReason, PreparationRefusal, PreparedComparison, PreparedEvidence, PreparedGit,
};
use crate::state::storage::change_evidence::writes::{
    AttestationInput, Attested, PreparedBody, PreparedCommit, PreparedExpectation, PreparedWrite,
    ScopeExpectation, VerifiedBaseline, WriteError, WriteScope, commit_attestation,
    commit_attestation_guarded, commit_prepared, commit_prepared_guarded, read_baseline,
    read_prepared_expectation, require_prepared_attestation,
};
use crate::state::storage::change_evidence::{
    EvidenceStorageError, ExactPreparedKey, resolve_or_provision_write_tx,
};
use chrono::{DateTime, Utc};
use gix::ObjectId;
use rusqlite::{Connection, TransactionBehavior, params};
#[cfg(any(windows, target_os = "linux"))]
use std::sync::atomic::AtomicBool;
#[cfg(any(windows, target_os = "linux"))]
use std::time::{Duration, Instant};
use uuid::Uuid;

const BASE: &str = "1111111111111111111111111111111111111111";
const HEAD: &str = "2222222222222222222222222222222222222222";
const TREE: &str = "3333333333333333333333333333333333333333";
const OTHER_TREE: &str = "4444444444444444444444444444444444444444";
const GUARD: [u8; 32] = [8; 32];
const TIME: &str = "2026-11-23T00:00:00Z";
const FIRST: &str = "2026-11-23T00:00:01Z";
const LATER: &str = "2026-11-23T00:00:02Z";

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

fn provision_scope(conn: &mut Connection) -> Uuid {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let scope = resolve_or_provision_write_tx(&tx, &GUARD, TIME).unwrap();
    tx.commit().unwrap();
    scope
}

fn seed_index(conn: &Connection, head: &str) {
    conn.execute(
        "INSERT OR REPLACE INTO index_metadata(key,value)
         VALUES ('head_hash',?1),('parser_version','1'),('last_indexed_at',?2)",
        params![head, TIME],
    )
    .unwrap();
}

fn setup(name: &str) -> (Connection, Uuid, String) {
    let mut conn = migrated();
    let digest = insert_baseline_row(&conn, name, &identity(BASE));
    let scope = provision_scope(&mut conn);
    seed_index(&conn, BASE);
    (conn, scope, digest)
}

fn read_verified(conn: &Connection, name: &str) -> VerifiedBaseline {
    let tx = conn.unchecked_transaction().unwrap();
    let baseline = read_baseline(&tx, &GUARD, name).unwrap();
    tx.commit().unwrap();
    baseline
}

fn prepared_key<'a>(name: &'a str, digest: &'a str) -> ExactPreparedKey<'a> {
    ExactPreparedKey::new(HEAD, BASE, name, digest).unwrap()
}

fn generation(head: &str) -> crate::commands::baseline::extract::capture_snapshot::IndexGeneration {
    crate::commands::baseline::extract::capture_snapshot::IndexGeneration {
        head_hash: Some(head.to_string()),
        parser_version: Some("1".to_string()),
        last_indexed_at: Some(TIME.to_string()),
    }
}

fn ordinary() -> AttestationEvidence {
    AttestationEvidence::Ordinary
}

fn opaque_at(base: &str, tree: &str, count: usize, commitment: [u8; 32]) -> AttestationEvidence {
    AttestationEvidence::Opaque {
        base: oid(base),
        tree: oid(tree),
        count,
        commitment,
    }
}

fn commit_guarded(
    conn: &mut Connection,
    scope: Uuid,
    key: &ExactPreparedKey<'_>,
    baseline: &VerifiedBaseline,
    observed: &str,
    evidence: AttestationEvidence,
) -> std::result::Result<Attested, WriteError> {
    let reproduced = baseline.set().clone();
    let generation = generation(BASE);
    commit_attestation_guarded(
        conn,
        WriteScope {
            guard: &GUARD,
            expected: ScopeExpectation::Existing(scope),
        },
        key,
        baseline,
        AttestationInput {
            reproduced: &reproduced,
            generation: &generation,
            observed: parse_time(observed),
            evidence,
        },
        #[cfg(target_os = "linux")]
        |_| Ok(()),
        |_| Ok(()),
    )
}

fn commit_wrapper(
    conn: &mut Connection,
    scope: Uuid,
    key: &ExactPreparedKey<'_>,
    baseline: &VerifiedBaseline,
    observed: &str,
    evidence: &AttestationEvidence,
) -> std::result::Result<Attested, WriteError> {
    let reproduced = baseline.set().clone();
    let generation = generation(BASE);
    commit_attestation(
        conn,
        WriteScope {
            guard: &GUARD,
            expected: ScopeExpectation::Existing(scope),
        },
        key,
        baseline,
        &reproduced,
        &generation,
        parse_time(observed),
        evidence,
    )
}

fn build_expectation(
    conn: &mut Connection,
    scope: Uuid,
    key: ExactPreparedKey<'_>,
    evidence: &AttestationEvidence,
) -> PreparedExpectation {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let expectation = read_prepared_expectation(
        &tx,
        WriteScope {
            guard: &GUARD,
            expected: ScopeExpectation::Existing(scope),
        },
        key,
        evidence,
    )
    .unwrap();
    tx.commit().unwrap();
    expectation
}

fn prepared_body(key: &ExactPreparedKey<'_>) -> PreparedBody {
    PreparedEvidence {
        git: PreparedGit::Partial {
            files: Vec::new(),
            total: Some(1),
            omitted: Some(1),
            reason_code: Some(GitPartialReason::UnsupportedTreePath),
        },
        comparison: PreparedComparison::Unavailable {
            reason_code: PreparationRefusal::UnsupportedTreePath,
        },
        index_marker: None,
    }
    .encode(key)
    .unwrap()
}

fn committed_prepared(
    conn: &mut Connection,
    expectation: PreparedExpectation,
    baseline: &VerifiedBaseline,
    generation: &crate::commands::baseline::extract::capture_snapshot::IndexGeneration,
    body: &PreparedBody,
) -> std::result::Result<PreparedCommit, WriteError> {
    commit_prepared_guarded(
        conn,
        expectation,
        PreparedWrite {
            baseline,
            index: generation,
            body,
            observed: parse_time(LATER),
        },
        #[cfg(target_os = "linux")]
        |_| Ok(()),
        |_| Ok(()),
    )
}

fn row_count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap()
}

fn attestation_row(conn: &Connection, name: &str) -> (i64, String, String, String) {
    conn.query_row(
        "SELECT attestation_version,input_identity_json,attestation_digest,observed_at
         FROM change_evidence_attestations WHERE baseline_name=?1",
        [name],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .unwrap()
}

fn compact(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap()
}

fn check_stored(
    version: i64,
    input: &str,
    digest: &str,
    key_base: &str,
    baseline: &VerifiedBaseline,
    expected: &AttestationEvidence,
) -> std::result::Result<(), EvidenceStorageError> {
    validate_stored_attestation(version, input, digest, key_base, baseline, expected)
}

#[test]
fn ordinary_attestation_v1_bytes_and_digest_are_frozen() {
    let conn = migrated();
    let identity = identity(BASE);
    let digest = insert_baseline_row(&conn, "fixture", &identity);
    let baseline = read_verified(&conn, "fixture");
    let key = prepared_key("fixture", &digest);

    let (version, input, attestation_digest) = encode_attestation(&baseline, &ordinary()).unwrap();
    assert_eq!(version, ORDINARY_ATTESTATION_VERSION);
    assert_eq!(version, 1);
    let expected_identity = canonical_identity_json(&identity).unwrap();
    assert_eq!(input, expected_identity);
    assert_eq!(input, baseline.identity_json());
    assert!(!input.contains("envelopeVersion"));
    let expected_digest = format!("blake3:{}", blake3::hash(input.as_bytes()).to_hex());
    assert_eq!(attestation_digest, expected_digest);
    assert_eq!(attestation_digest, content_digest(&input));

    verify_attestation_v1(1, &input, &attestation_digest, &input, &expected_digest).unwrap();
    assert!(matches!(
        verify_attestation_v1(2, &input, &attestation_digest, &input, &expected_digest),
        Err(EvidenceStorageError::Corrupt)
    ));
    validate_stored_attestation(
        1,
        &input,
        &attestation_digest,
        key.base,
        &baseline,
        &ordinary(),
    )
    .unwrap();
}

#[test]
fn opaque_attestation_v2_envelope_is_canonical_bounded_and_domain_separated() {
    let conn = migrated();
    let fixture_identity = identity(BASE);
    insert_baseline_row(&conn, "fixture", &fixture_identity);
    let baseline = read_verified(&conn, "fixture");
    let evidence = opaque_at(BASE, TREE, 2, [7; 32]);

    let (version, envelope_json, attestation_digest) =
        encode_attestation(&baseline, &evidence).unwrap();
    assert_eq!(version, OPAQUE_ATTESTATION_VERSION);
    assert_eq!(version, 2);
    assert!(envelope_json.len() <= MAX_ATTESTATION_ENVELOPE_BYTES);
    assert!(!envelope_json.contains('\n'));
    assert!(!envelope_json.contains("links/"));
    assert!(!envelope_json.contains("canary"));
    assert_eq!(
        serde_json::to_string(&serde_json::from_str::<serde_json::Value>(&envelope_json).unwrap())
            .unwrap(),
        envelope_json
    );
    let value: serde_json::Value = serde_json::from_str(&envelope_json).unwrap();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "envelopeVersion",
            "policyVersion",
            "identity",
            "base",
            "tree",
            "entryCount",
            "entryCommitment"
        ]
    );
    assert_eq!(value["envelopeVersion"].as_u64(), Some(2));
    assert_eq!(value["policyVersion"].as_u64(), Some(1));
    assert_eq!(
        value["identity"],
        serde_json::to_value(&fixture_identity).unwrap()
    );
    assert_eq!(value["base"].as_str(), Some(BASE));
    assert_eq!(value["tree"].as_str(), Some(TREE));
    assert_eq!(value["entryCount"].as_u64(), Some(2));
    let expected_commitment = format!("blake3:{}", blake3::Hash::from_bytes([7; 32]).to_hex());
    assert_eq!(
        value["entryCommitment"].as_str(),
        Some(expected_commitment.as_str())
    );
    assert!(attestation_digest.starts_with("blake3:"));
    assert_eq!(
        attestation_digest,
        opaque_attestation_digest(&envelope_json)
    );
    assert_ne!(attestation_digest, content_digest(&envelope_json));
    validate_stored_attestation(
        2,
        &envelope_json,
        &attestation_digest,
        BASE,
        &baseline,
        &evidence,
    )
    .unwrap();

    for changed in [
        opaque_at(HEAD, TREE, 2, [7; 32]),
        opaque_at(BASE, OTHER_TREE, 2, [7; 32]),
        opaque_at(BASE, TREE, 3, [7; 32]),
        opaque_at(BASE, TREE, 2, [8; 32]),
    ] {
        let (_, changed_json, changed_digest) = encode_attestation(&baseline, &changed).unwrap();
        assert_ne!(changed_json, envelope_json);
        assert_ne!(changed_digest, attestation_digest);
    }
    let other_identity = identity(HEAD);
    insert_baseline_row(&conn, "other", &other_identity);
    let other_baseline = read_verified(&conn, "other");
    let (_, other_json, other_digest) = encode_attestation(&other_baseline, &evidence).unwrap();
    assert_ne!(other_json, envelope_json);
    assert_ne!(other_digest, attestation_digest);

    // The envelope cap is 32 KiB so a near-cap 16 KiB baseline identity still
    // encodes and verifies, while remaining above the old 16 KiB read bound.
    let mut near_cap = identity(BASE);
    let base_len = canonical_identity_json(&near_cap).unwrap().len();
    let target = 16_300usize;
    near_cap.ledgerful_version = format!(
        "{}{}",
        near_cap.ledgerful_version,
        "a".repeat(target - base_len)
    );
    let near_identity_json = canonical_identity_json(&near_cap).unwrap();
    assert_eq!(near_identity_json.len(), target);
    insert_baseline_row(&conn, "near-cap", &near_cap);
    let near_baseline = read_verified(&conn, "near-cap");
    let (_, near_json, near_digest) = encode_attestation(&near_baseline, &evidence).unwrap();
    assert!(near_json.len() > 16 * 1024);
    assert!(near_json.len() <= MAX_ATTESTATION_ENVELOPE_BYTES);
    validate_stored_attestation(2, &near_json, &near_digest, BASE, &near_baseline, &evidence)
        .unwrap();
}

#[test]
fn opaque_attestation_rejects_corrupt_swapped_oversized_and_unrecognized_rows() {
    let mut conn = migrated();
    let identity_a = identity(BASE);
    let mut identity_b = identity(BASE);
    identity_b.ledgerful_version = "0.2.25 (bbbbbbb)".to_string();
    insert_baseline_row(&conn, "fixture", &identity_a);
    insert_baseline_row(&conn, "swapped", &identity_b);
    let baseline_a = read_verified(&conn, "fixture");
    let baseline_b = read_verified(&conn, "swapped");
    let scope = provision_scope(&mut conn);
    seed_index(&conn, BASE);
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);
    let (_, envelope_json, digest) = encode_attestation(&baseline_a, &evidence).unwrap();
    check_stored(2, &envelope_json, &digest, BASE, &baseline_a, &evidence).unwrap();

    // Identity swap and every expected field mismatch.
    assert!(matches!(
        check_stored(2, &envelope_json, &digest, BASE, &baseline_b, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        check_stored(2, &envelope_json, &digest, HEAD, &baseline_a, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));
    for expected in [
        opaque_at(HEAD, TREE, 1, [7; 32]),
        opaque_at(BASE, OTHER_TREE, 1, [7; 32]),
        opaque_at(BASE, TREE, 2, [7; 32]),
        opaque_at(BASE, TREE, 1, [8; 32]),
    ] {
        assert!(matches!(
            check_stored(2, &envelope_json, &digest, BASE, &baseline_a, &expected),
            Err(EvidenceStorageError::Corrupt)
        ));
    }
    assert!(matches!(
        check_stored(
            2,
            &envelope_json,
            &content_digest(&envelope_json),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        check_stored(3, &envelope_json, &digest, BASE, &baseline_a, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        check_stored(1, &envelope_json, &digest, BASE, &baseline_a, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));

    // Reordered fields, extra field, whitespace and altered envelope fields.
    let mut value: serde_json::Value = serde_json::from_str(&envelope_json).unwrap();
    value["envelopeVersion"] = serde_json::json!(3);
    let altered = compact(&value);
    assert!(matches!(
        check_stored(
            2,
            &altered,
            &opaque_attestation_digest(&altered),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    let mut value: serde_json::Value = serde_json::from_str(&envelope_json).unwrap();
    value["policyVersion"] = serde_json::json!(2);
    let altered = compact(&value);
    assert!(matches!(
        check_stored(
            2,
            &altered,
            &opaque_attestation_digest(&altered),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    let mut value: serde_json::Value = serde_json::from_str(&envelope_json).unwrap();
    value["extra"] = serde_json::json!(true);
    let altered = compact(&value);
    assert!(matches!(
        check_stored(
            2,
            &altered,
            &opaque_attestation_digest(&altered),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    let mut value: serde_json::Value = serde_json::from_str(&envelope_json).unwrap();
    value["identity"] = serde_json::to_value(&identity_b).unwrap();
    let altered = compact(&value);
    assert!(matches!(
        check_stored(
            2,
            &altered,
            &opaque_attestation_digest(&altered),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    let value: serde_json::Value = serde_json::from_str(&envelope_json).unwrap();
    let object = value.as_object().unwrap();
    let reordered = [
        "tree",
        "envelopeVersion",
        "policyVersion",
        "identity",
        "base",
        "entryCount",
        "entryCommitment",
    ]
    .iter()
    .map(|key| ((*key).to_string(), object.get(*key).unwrap().clone()))
    .collect::<serde_json::Map<_, _>>();
    let reordered = compact(&serde_json::Value::Object(reordered));
    assert!(matches!(
        check_stored(
            2,
            &reordered,
            &opaque_attestation_digest(&reordered),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    let whitespace = format!(" {envelope_json}");
    assert!(matches!(
        check_stored(
            2,
            &whitespace,
            &opaque_attestation_digest(&whitespace),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    let oversized = format!(
        "{envelope_json}{}",
        " ".repeat(MAX_ATTESTATION_ENVELOPE_BYTES + 1)
    );
    assert!(matches!(
        check_stored(
            2,
            &oversized,
            &opaque_attestation_digest(&oversized),
            BASE,
            &baseline_a,
            &evidence
        ),
        Err(EvidenceStorageError::Corrupt)
    ));

    // Zero and oversized expectations are rejected by the encoder/validator.
    assert!(matches!(
        encode_attestation(&baseline_a, &opaque_at(BASE, TREE, 0, [7; 32])),
        Err(EvidenceStorageError::InvalidInput)
    ));
    assert!(matches!(
        check_stored(
            2,
            &envelope_json,
            &digest,
            BASE,
            &baseline_a,
            &opaque_at(BASE, TREE, 0, [7; 32])
        ),
        Err(EvidenceStorageError::Corrupt)
    ));

    // An oversized stored row is rejected by the SQL reader before parsing.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let scope_key = scope.to_string();
    tx.execute(
        "INSERT INTO change_evidence_names(repo_scope,baseline_name) VALUES (?1,'swapped')",
        params![scope_key],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO change_evidence_attestations
         (repo_scope,base,baseline_name,baseline_digest,attestation_version,
          input_identity_json,attestation_digest,observed_at)
         VALUES (?1,?2,'swapped',?3,2,?4,?5,?6)",
        params![
            scope_key,
            BASE,
            baseline_b.digest(),
            oversized,
            format!("blake3:{}", "0".repeat(64)),
            TIME
        ],
    )
    .unwrap();
    let swapped_key = prepared_key("swapped", baseline_b.digest());
    assert!(matches!(
        read_attestation(&tx, &scope_key, &swapped_key, &baseline_b, &evidence),
        Err(WriteError::Corrupt)
    ));
    tx.rollback().unwrap();

    // A digest swap is rejected on the frozen ordinary v1 path too.
    let (_, json, digest) = encode_attestation(&baseline_a, &ordinary()).unwrap();
    assert!(matches!(
        check_stored(1, &json, &digest, BASE, &baseline_a, &ordinary()),
        Ok(())
    ));
    assert!(matches!(
        check_stored(
            1,
            &json,
            &format!("blake3:{}", "0".repeat(64)),
            BASE,
            &baseline_a,
            &ordinary()
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
}

#[test]
fn frozen_v1_attestation_reader_refuses_v2_and_accepts_v1() {
    let (mut conn, scope, digest) = setup("fixture");
    let baseline = read_verified(&conn, "fixture");
    let key = prepared_key("fixture", &digest);
    let identity_json = baseline.identity_json().to_owned();
    let expected_digest = content_digest(&identity_json);

    verify_attestation_v1(
        1,
        &identity_json,
        &expected_digest,
        &identity_json,
        &expected_digest,
    )
    .unwrap();
    assert!(matches!(
        verify_attestation_v1(
            2,
            &identity_json,
            &expected_digest,
            &identity_json,
            &expected_digest
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        verify_attestation_v1(
            2,
            "not-json",
            &expected_digest,
            &identity_json,
            &expected_digest
        ),
        Err(EvidenceStorageError::Corrupt)
    ));

    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, ordinary()).unwrap();
    let scope_key = scope.to_string();
    assert_eq!(
        read_attestation(&conn, &scope_key, &key, &baseline, &ordinary()).unwrap(),
        Some(parse_time(FIRST))
    );

    let opaque_digest = insert_baseline_row(&conn, "opaque", &identity(BASE));
    let opaque_baseline = read_verified(&conn, "opaque");
    let opaque_key = prepared_key("opaque", &opaque_digest);
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);
    commit_guarded(
        &mut conn,
        scope,
        &opaque_key,
        &opaque_baseline,
        FIRST,
        evidence,
    )
    .unwrap();
    let (version, v2_json, v2_digest) = encode_attestation(&opaque_baseline, &evidence).unwrap();
    assert_eq!(version, 2);
    assert!(matches!(
        verify_attestation_v1(
            2,
            &v2_json,
            &v2_digest,
            opaque_baseline.identity_json(),
            &expected_digest
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        validate_stored_attestation(2, &v2_json, &v2_digest, BASE, &opaque_baseline, &ordinary()),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        read_attestation(
            &conn,
            &scope_key,
            &opaque_key,
            &opaque_baseline,
            &ordinary()
        ),
        Err(WriteError::Corrupt)
    ));
}

#[test]
fn v1_and_v2_expectations_never_upgrade_or_downgrade() {
    let (mut conn, scope, digest) = setup("fixture");
    let baseline = read_verified(&conn, "fixture");
    let key = prepared_key("fixture", &digest);
    let scope_key = scope.to_string();
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);

    let first = commit_guarded(&mut conn, scope, &key, &baseline, FIRST, ordinary()).unwrap();
    assert_eq!(first.observed, parse_time(FIRST));
    let (version, input, stored_digest, observed) = attestation_row(&conn, "fixture");
    assert_eq!(version, 1);
    assert_eq!(input, baseline.identity_json());
    assert_eq!(stored_digest, content_digest(baseline.identity_json()));
    assert_eq!(parse_time(&observed), parse_time(FIRST));

    // An existing v1 row under the opaque expectation is corrupt even though
    // its v1 bytes and digest match the baseline identity.
    assert!(matches!(
        read_attestation(&conn, &scope_key, &key, &baseline, &evidence),
        Err(WriteError::Corrupt)
    ));
    assert!(matches!(
        validate_stored_attestation(1, &input, &stored_digest, BASE, &baseline, &evidence),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        commit_guarded(&mut conn, scope, &key, &baseline, LATER, evidence),
        Err(WriteError::Corrupt)
    ));
    assert_eq!(
        attestation_row(&conn, "fixture"),
        (1, input.clone(), stored_digest.clone(), observed.clone())
    );

    // Repeated ordinary attestation returns the original observation unchanged.
    let repeated = commit_guarded(&mut conn, scope, &key, &baseline, LATER, ordinary()).unwrap();
    assert_eq!(repeated.observed, parse_time(FIRST));
    assert_eq!(
        attestation_row(&conn, "fixture"),
        (1, input, stored_digest, observed)
    );

    // The immutability trigger refuses UPDATE.
    let update = conn
        .execute(
            "UPDATE change_evidence_attestations SET observed_at=?1 WHERE baseline_name='fixture'",
            [LATER],
        )
        .unwrap_err();
    assert!(
        update
            .to_string()
            .contains("change-evidence-attestation-immutable")
    );
    assert_eq!(
        parse_time(&attestation_row(&conn, "fixture").3),
        parse_time(FIRST)
    );

    // A v2 row under an ordinary expectation is corrupt and never downgraded.
    let v2_digest = insert_baseline_row(&conn, "opaque", &identity(BASE));
    let v2_baseline = read_verified(&conn, "opaque");
    let v2_key = prepared_key("opaque", &v2_digest);
    let v2_first =
        commit_guarded(&mut conn, scope, &v2_key, &v2_baseline, FIRST, evidence).unwrap();
    assert_eq!(v2_first.observed, parse_time(FIRST));
    let (v2_version, v2_input, v2_stored_digest, v2_observed) = attestation_row(&conn, "opaque");
    assert_eq!(v2_version, 2);
    assert!(matches!(
        read_attestation(&conn, &scope_key, &v2_key, &v2_baseline, &ordinary()),
        Err(WriteError::Corrupt)
    ));
    assert!(matches!(
        validate_stored_attestation(
            2,
            &v2_input,
            &v2_stored_digest,
            BASE,
            &v2_baseline,
            &ordinary()
        ),
        Err(EvidenceStorageError::Corrupt)
    ));
    assert!(matches!(
        commit_guarded(&mut conn, scope, &v2_key, &v2_baseline, LATER, ordinary()),
        Err(WriteError::Corrupt)
    ));
    assert_eq!(
        attestation_row(&conn, "opaque"),
        (
            2,
            v2_input.clone(),
            v2_stored_digest.clone(),
            v2_observed.clone()
        )
    );
    let repeated_v2 =
        commit_guarded(&mut conn, scope, &v2_key, &v2_baseline, LATER, evidence).unwrap();
    assert_eq!(repeated_v2.observed, parse_time(FIRST));
    assert_eq!(
        attestation_row(&conn, "opaque"),
        (2, v2_input, v2_stored_digest, v2_observed)
    );
}

#[test]
fn registered_schema_allows_one_version_per_key_without_migration() {
    let mut conn = Connection::open_in_memory().unwrap();
    let migration_count = get_migrations_count();
    // m57 corresponds to schema 61; m58 adds change-evidence storage, m59
    // changes observability marks, m60 adds `file_uses` and m61 the route mounts. No migration is
    // added for version 2.
    assert_eq!(migration_count, 66);
    get_migrations().to_latest(&mut conn).unwrap();
    assert_eq!(get_migrations_count(), migration_count);
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(user_version, migration_count as i64);

    let mut statement = conn
        .prepare("PRAGMA table_info(change_evidence_attestations)")
        .unwrap();
    let columns: Vec<(String, String, i64, i64)> = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    drop(statement);
    let version_column = columns
        .iter()
        .find(|column| column.0 == "attestation_version")
        .unwrap();
    assert_eq!(version_column.1, "INTEGER");
    assert_eq!(version_column.2, 1);
    assert_eq!(version_column.3, 0);
    let primary_key: Vec<(i64, &str)> = columns
        .iter()
        .filter(|column| column.3 != 0)
        .map(|column| (column.3, column.0.as_str()))
        .collect();
    assert_eq!(
        primary_key,
        vec![
            (1i64, "repo_scope"),
            (2i64, "base"),
            (3i64, "baseline_name"),
            (4i64, "baseline_digest")
        ]
    );
    let table_sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='change_evidence_attestations'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(table_sql.contains("attestation_version INTEGER NOT NULL"));
    assert!(!table_sql.contains("CHECK"));
    let trigger_sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='trigger' AND name='change_evidence_attestation_immutable'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(trigger_sql.contains("RAISE(ABORT, 'change-evidence-attestation-immutable')"));

    conn.pragma_update(None, "foreign_keys", true).unwrap();
    let digest = insert_baseline_row(&conn, "fixture", &identity(BASE));
    let scope = provision_scope(&mut conn);
    let scope_key = scope.to_string();
    conn.execute(
        "INSERT INTO change_evidence_names(repo_scope,baseline_name) VALUES (?1,'fixture')",
        params![scope_key],
    )
    .unwrap();
    let identity_json = canonical_identity_json(&identity(BASE)).unwrap();
    conn.execute(
        "INSERT INTO change_evidence_attestations
         (repo_scope,base,baseline_name,baseline_digest,attestation_version,
          input_identity_json,attestation_digest,observed_at)
         VALUES (?1,?2,'fixture',?3,1,?4,?5,?6)",
        params![
            scope_key,
            BASE,
            digest,
            identity_json,
            content_digest(&identity_json),
            TIME
        ],
    )
    .unwrap();
    let duplicate = conn
        .execute(
            "INSERT INTO change_evidence_attestations
             (repo_scope,base,baseline_name,baseline_digest,attestation_version,
              input_identity_json,attestation_digest,observed_at)
             VALUES (?1,?2,'fixture',?3,2,?4,?5,?6)",
            params![
                scope_key,
                BASE,
                digest,
                identity_json,
                content_digest(&identity_json),
                TIME
            ],
        )
        .unwrap_err();
    assert!(matches!(
        duplicate,
        rusqlite::Error::SqliteFailure(code, _)
            if code.code == rusqlite::ErrorCode::ConstraintViolation
    ));
    assert_eq!(row_count(&conn, "change_evidence_attestations"), 1);
    let update = conn
        .execute(
            "UPDATE change_evidence_attestations SET attestation_version=2",
            [],
        )
        .unwrap_err();
    assert!(
        update
            .to_string()
            .contains("change-evidence-attestation-immutable")
    );
    let stored_version: i64 = conn
        .query_row(
            "SELECT attestation_version FROM change_evidence_attestations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored_version, 1);
}

#[test]
fn all_attestation_readers_require_explicit_evidence_and_reject_v1_under_opaque() {
    let (mut conn, scope, digest) = setup("fixture");
    let baseline = read_verified(&conn, "fixture");
    let key = prepared_key("fixture", &digest);
    let scope_key = scope.to_string();
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);
    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, ordinary()).unwrap();

    assert_eq!(
        read_attestation(&conn, &scope_key, &key, &baseline, &ordinary()).unwrap(),
        Some(parse_time(FIRST))
    );
    assert!(matches!(
        read_attestation(&conn, &scope_key, &key, &baseline, &evidence),
        Err(WriteError::Corrupt)
    ));
    require_prepared_attestation(&conn, scope, &key, &baseline, &ordinary()).unwrap();
    assert!(matches!(
        require_prepared_attestation(&conn, scope, &key, &baseline, &evidence),
        Err(WriteError::Corrupt)
    ));

    let absent_digest = insert_baseline_row(&conn, "absent", &identity(BASE));
    let absent_baseline = read_verified(&conn, "absent");
    let absent_key = prepared_key("absent", &absent_digest);
    assert_eq!(
        read_attestation(
            &conn,
            &scope_key,
            &absent_key,
            &absent_baseline,
            &ordinary()
        )
        .unwrap(),
        None
    );
    assert_eq!(
        read_attestation(&conn, &scope_key, &absent_key, &absent_baseline, &evidence).unwrap(),
        None
    );
    assert!(matches!(
        require_prepared_attestation(&conn, scope, &absent_key, &absent_baseline, &ordinary()),
        Err(WriteError::AttestationMissing)
    ));
    assert!(matches!(
        require_prepared_attestation(&conn, scope, &absent_key, &absent_baseline, &evidence),
        Err(WriteError::AttestationMissing)
    ));
}

#[test]
fn all_attestation_writers_persist_only_verified_versions_and_never_default_ordinary() {
    // Wrapper and guarded v1 ordinary write.
    let (mut conn, scope, digest) = setup("fixture");
    let baseline = read_verified(&conn, "fixture");
    let key = prepared_key("fixture", &digest);
    let written = commit_wrapper(&mut conn, scope, &key, &baseline, FIRST, &ordinary()).unwrap();
    assert_eq!(written.observed, parse_time(FIRST));
    let (version, input, stored_digest, observed) = attestation_row(&conn, "fixture");
    assert_eq!(version, 1);
    assert_eq!(input, baseline.identity_json());
    assert_eq!(stored_digest, content_digest(baseline.identity_json()));
    assert_eq!(observed, parse_time(FIRST).to_rfc3339());
    let repeated = commit_wrapper(&mut conn, scope, &key, &baseline, LATER, &ordinary()).unwrap();
    assert_eq!(repeated.observed, parse_time(FIRST));
    assert_eq!(row_count(&conn, "change_evidence_attestations"), 1);

    // Guarded v2 opaque write.
    let (mut conn, scope, digest) = setup("opaque");
    let baseline = read_verified(&conn, "opaque");
    let key = prepared_key("opaque", &digest);
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);
    let written = commit_guarded(&mut conn, scope, &key, &baseline, FIRST, evidence).unwrap();
    assert_eq!(written.observed, parse_time(FIRST));
    let (version, input, stored_digest, observed) = attestation_row(&conn, "opaque");
    let (encoded_version, encoded_input, encoded_digest) =
        encode_attestation(&baseline, &evidence).unwrap();
    assert_eq!(version, encoded_version);
    assert_eq!(version, 2);
    assert_eq!(input, encoded_input);
    assert_eq!(stored_digest, encoded_digest);
    assert_eq!(parse_time(&observed), parse_time(FIRST));
    let repeated = commit_guarded(&mut conn, scope, &key, &baseline, LATER, evidence).unwrap();
    assert_eq!(repeated.observed, parse_time(FIRST));
    assert_eq!(row_count(&conn, "change_evidence_attestations"), 1);

    // Evidence base mismatch and zero count never insert a row.
    let (mut conn, scope, digest) = setup("mismatch");
    let baseline = read_verified(&conn, "mismatch");
    let key = prepared_key("mismatch", &digest);
    assert!(matches!(
        commit_guarded(
            &mut conn,
            scope,
            &key,
            &baseline,
            FIRST,
            opaque_at(HEAD, TREE, 1, [7; 32])
        ),
        Err(WriteError::InvalidInput)
    ));
    assert_eq!(row_count(&conn, "change_evidence_attestations"), 0);
    assert!(matches!(
        commit_guarded(
            &mut conn,
            scope,
            &key,
            &baseline,
            FIRST,
            opaque_at(BASE, TREE, 0, [7; 32])
        ),
        Err(WriteError::InvalidInput)
    ));
    assert_eq!(row_count(&conn, "change_evidence_attestations"), 0);

    // Existing v1 under Opaque and v2 under Ordinary never update a row.
    let (mut conn, scope, digest) = setup("v1-existing");
    let baseline = read_verified(&conn, "v1-existing");
    let key = prepared_key("v1-existing", &digest);
    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, ordinary()).unwrap();
    let before = attestation_row(&conn, "v1-existing");
    assert!(matches!(
        commit_guarded(
            &mut conn,
            scope,
            &key,
            &baseline,
            LATER,
            opaque_at(BASE, TREE, 1, [7; 32])
        ),
        Err(WriteError::Corrupt)
    ));
    assert_eq!(attestation_row(&conn, "v1-existing"), before);
    assert_eq!(row_count(&conn, "change_evidence_attestations"), 1);
}

#[test]
fn prepared_write_requires_matching_v2_attestation() {
    // Matching v2 attestation and expectation with Git evidence succeeds.
    let (mut conn, scope, digest) = setup("prepared");
    let baseline = read_verified(&conn, "prepared");
    let evidence = opaque_at(BASE, TREE, 1, [7; 32]);
    let key = prepared_key("prepared", &digest);
    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, evidence).unwrap();
    let body = prepared_body(&key);
    let expectation = build_expectation(
        &mut conn,
        scope,
        prepared_key("prepared", &digest),
        &evidence,
    );
    let committed =
        committed_prepared(&mut conn, expectation, &baseline, &generation(BASE), &body).unwrap();
    assert_eq!(committed.generation, 1);
    assert_eq!(row_count(&conn, "change_evidence_prepared"), 1);

    // The non-guarded wrapper accepts the same matching v2 expectation.
    let (mut conn, scope, digest) = setup("wrapper");
    let baseline = read_verified(&conn, "wrapper");
    let key = prepared_key("wrapper", &digest);
    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, evidence).unwrap();
    let body = prepared_body(&key);
    let expectation = build_expectation(
        &mut conn,
        scope,
        prepared_key("wrapper", &digest),
        &evidence,
    );
    let committed = commit_prepared(
        &mut conn,
        expectation,
        &baseline,
        &generation(BASE),
        &body,
        parse_time(LATER),
    )
    .unwrap();
    assert_eq!(committed.generation, 1);
    assert_eq!(row_count(&conn, "change_evidence_prepared"), 1);

    // Missing attestation writes no prepared record.
    let (mut conn, scope, digest) = setup("missing");
    let baseline = read_verified(&conn, "missing");
    let key = prepared_key("missing", &digest);
    let body = prepared_body(&key);
    let expectation = build_expectation(
        &mut conn,
        scope,
        prepared_key("missing", &digest),
        &evidence,
    );
    assert!(matches!(
        committed_prepared(&mut conn, expectation, &baseline, &generation(BASE), &body),
        Err(WriteError::AttestationMissing)
    ));
    assert_eq!(row_count(&conn, "change_evidence_prepared"), 0);

    // A v1 attestation under an opaque expectation writes no prepared record.
    let (mut conn, scope, digest) = setup("v1");
    let baseline = read_verified(&conn, "v1");
    let key = prepared_key("v1", &digest);
    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, ordinary()).unwrap();
    let body = prepared_body(&key);
    let expectation = build_expectation(&mut conn, scope, prepared_key("v1", &digest), &evidence);
    assert!(matches!(
        committed_prepared(&mut conn, expectation, &baseline, &generation(BASE), &body),
        Err(WriteError::Corrupt)
    ));
    assert_eq!(row_count(&conn, "change_evidence_prepared"), 0);

    // A mismatched v2 tree evidence also writes no prepared record.
    let (mut conn, scope, digest) = setup("wrong-tree");
    let baseline = read_verified(&conn, "wrong-tree");
    let key = prepared_key("wrong-tree", &digest);
    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, evidence).unwrap();
    let body = prepared_body(&key);
    let wrong = opaque_at(BASE, OTHER_TREE, 1, [7; 32]);
    let expectation = build_expectation(
        &mut conn,
        scope,
        prepared_key("wrong-tree", &digest),
        &wrong,
    );
    assert!(matches!(
        committed_prepared(&mut conn, expectation, &baseline, &generation(BASE), &body),
        Err(WriteError::Corrupt)
    ));
    assert_eq!(row_count(&conn, "change_evidence_prepared"), 0);

    // A matching v2 row under an ordinary expectation is also rejected.
    let (mut conn, scope, digest) = setup("v2-ordinary");
    let baseline = read_verified(&conn, "v2-ordinary");
    let key = prepared_key("v2-ordinary", &digest);
    commit_guarded(&mut conn, scope, &key, &baseline, FIRST, evidence).unwrap();
    let body = prepared_body(&key);
    let expectation = build_expectation(
        &mut conn,
        scope,
        prepared_key("v2-ordinary", &digest),
        &ordinary(),
    );
    assert!(matches!(
        committed_prepared(&mut conn, expectation, &baseline, &generation(BASE), &body),
        Err(WriteError::Corrupt)
    ));
    assert_eq!(row_count(&conn, "change_evidence_prepared"), 0);
}

#[cfg(any(windows, target_os = "linux"))]
mod derivation_fixtures {
    use super::*;
    use crate::state::storage::change_evidence::writes::content_digest;
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::AtomicBool;

    pub(super) fn git_command(root: &Path, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("missing-fixture-config"))
            .env("XDG_CONFIG_HOME", root.join("missing-fixture-xdg-config"))
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_AUTHOR_NAME", "Fixture Operator")
            .env("GIT_COMMITTER_NAME", "Fixture Operator")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .args(args);
        command
    }

    pub(super) fn git(root: &Path, args: &[&str]) -> String {
        let output = git_command(root, args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub(super) fn git_stdin(root: &Path, args: &[&str], input: &[u8]) -> String {
        let mut child = git_command(root, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub(super) fn physical_root(dir: &tempfile::TempDir) -> PathBuf {
        #[cfg(windows)]
        let physical = dunce::canonicalize(dir.path()).expect("canonicalize private fixture");
        #[cfg(not(windows))]
        let physical = std::fs::canonicalize(dir.path()).expect("canonicalize private fixture");
        physical
    }

    pub(super) const FIXTURE_SCOPE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

    pub(super) fn observed_scope_guard(
        root: &Path,
        head: &str,
        base: &str,
    ) -> crate::change_evidence::scope::ScopeGuard {
        let layout = Layout::new(camino::Utf8Path::from_path(root).expect("utf8 fixture root"));
        let interrupted = AtomicBool::new(false);
        let memory = crate::change_evidence::buffer::MemoryBudget::new(4 * 1024 * 1024);
        let mut observation = Observation::open_scoped(
            &layout,
            crate::state::layout::StateDirOrigin::RepositoryLocal,
            Instant::now() + Duration::from_secs(30),
            &interrupted,
            4 * 1024 * 1024,
            64 * 1024 * 1024,
            &memory,
        )
        .expect("open scoped fixture observation");
        let pair = observation
            .observe_scoped_commit_pair(
                &layout,
                crate::state::layout::StateDirOrigin::RepositoryLocal,
                oid(head),
                oid(base),
            )
            .expect("observe fixture commit pair");
        *pair.guard()
    }

    pub(super) fn refused_attempt_payload() -> crate::commands::verify::AttemptPayload {
        use crate::change_evidence::attempt_projection::{
            AttemptKind, Prediction, Projection, Sample, Scope,
        };
        use crate::verify::selection_evidence::{PredictionState, SelectionBasis};
        let projection = Projection {
            schema_version: 1,
            selection_schema_version: 1,
            attempt_kind: AttemptKind::Refused,
            scope_requested: Scope::Fast,
            scope_executed: Scope::Refused,
            basis: SelectionBasis::Refused,
            prediction: Prediction {
                state: PredictionState::NotApplicable,
                warning_count: 0,
                impact_freshness: None,
            },
            steps: Vec::new(),
            omissions: vec!["refused-no-commands-run"],
            limitation_codes: vec!["selection-soundness-not-established"],
            partial: false,
            sample: Sample {
                complete: true,
                omitted: 0,
            },
        };
        crate::commands::verify::AttemptPayload::from_storage_test_projection(projection)
    }

    pub(super) fn prepared_fixture_payload() -> (String, String) {
        let evidence = PreparedEvidence {
            git: PreparedGit::Partial {
                files: Vec::new(),
                total: Some(1),
                omitted: Some(1),
                reason_code: Some(GitPartialReason::UnsupportedTreePath),
            },
            comparison: PreparedComparison::Unavailable {
                reason_code: PreparationRefusal::UnsupportedTreePath,
            },
            index_marker: None,
        };
        let json = serde_json::to_string(&evidence).expect("serialize prepared fixture");
        let digest = content_digest(&json);
        (json, digest)
    }

    #[allow(dead_code, reason = "fields are read by web-gated server tests")]
    pub(super) struct SeededEvidence {
        pub(super) scope: Uuid,
        pub(super) digest: String,
        pub(super) attempt_id: Uuid,
    }

    /// Seed one real scope guard, v1 or v2 attestation, prepared row and an
    /// attempt row for the exact head/base pair.
    pub(super) fn seed_evidence_database(
        root: &Path,
        head: &str,
        base: &str,
        name: &str,
        evidence: &AttestationEvidence,
    ) -> SeededEvidence {
        let path = root.join(".ledgerful/state/ledger.db");
        let mut conn = Connection::open(&path).unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        let guard = observed_scope_guard(root, head, base);
        let scope = Uuid::parse_str(FIXTURE_SCOPE).unwrap();
        let scope_key = scope.hyphenated().to_string();
        let existing_scopes: i64 = conn
            .query_row("SELECT COUNT(*) FROM change_evidence_scopes", [], |row| {
                row.get(0)
            })
            .unwrap();
        if existing_scopes == 0 {
            conn.execute(
                "INSERT INTO change_evidence_scopes(repo_scope,scope_guard,created_at)
                 VALUES (?1,?2,?3)",
                params![scope_key, guard.as_bytes().as_slice(), TIME],
            )
            .unwrap();
        } else {
            let stored: (String, Vec<u8>) = conn
                .query_row(
                    "SELECT repo_scope, scope_guard FROM change_evidence_scopes",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(stored.0, scope_key, "fixture reuses one real scope");
            assert_eq!(stored.1.as_slice(), guard.as_bytes().as_slice());
        }
        let identity = identity(base);
        let digest = insert_baseline_row(&conn, name, &identity);
        conn.execute(
            "INSERT INTO change_evidence_names(repo_scope,baseline_name)
             VALUES (?1,?2)",
            params![scope_key, name],
        )
        .unwrap();
        let baseline = {
            let tx = conn.unchecked_transaction().unwrap();
            let baseline = read_baseline(&tx, guard.as_bytes(), name).unwrap();
            tx.commit().unwrap();
            baseline
        };
        let (version, input_json, attestation_digest) =
            encode_attestation(&baseline, evidence).unwrap();
        conn.execute(
            "INSERT INTO change_evidence_attestations
             (repo_scope,base,baseline_name,baseline_digest,attestation_version,
              input_identity_json,attestation_digest,observed_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                scope_key,
                base,
                name,
                digest,
                version,
                input_json,
                attestation_digest,
                TIME
            ],
        )
        .unwrap();
        let (prepared_json, prepared_digest) = prepared_fixture_payload();
        conn.execute(
            "INSERT INTO change_evidence_prepared
             (repo_scope,head,base,baseline_name,baseline_digest,generation,payload_version,
              payload_json,payload_digest,captured_at)
             VALUES (?1,?2,?3,?4,?5,1,1,?6,?7,?8)",
            params![
                scope_key,
                head,
                base,
                name,
                digest,
                prepared_json,
                prepared_digest,
                "2020-01-01T00:00:00Z"
            ],
        )
        .unwrap();
        let attempt_id = Uuid::new_v4();
        let payload = refused_attempt_payload();
        conn.execute(
            "INSERT INTO change_evidence_attempts
             (repo_scope,attempt_id,head,attempt_kind,originally_bound,run_id,sample_count,
              payload_version,payload_json,payload_digest,observed_from,observed_to)
             VALUES (?1,?2,?3,?4,0,NULL,0,?5,?6,?7,?8,?8)",
            params![
                scope_key,
                attempt_id.hyphenated().to_string(),
                head,
                payload.kind(),
                i64::from(payload.version()),
                payload.json(),
                payload.digest(),
                TIME
            ],
        )
        .unwrap();
        SeededEvidence {
            scope,
            digest,
            attempt_id,
        }
    }

    #[cfg(feature = "web")]
    pub(super) fn run_read_response(
        layout: Layout,
        query: crate::change_evidence::http_query::ChangeEvidenceQuery,
    ) -> std::result::Result<
        crate::change_evidence::http_worker::DetachedResponse,
        crate::change_evidence::http_worker::WorkerError,
    > {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let gate = crate::change_evidence::http_worker::WorkerGate::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            gate.try_start(deadline, move |worker| {
                crate::commands::web::server::read_response_for_test(
                    query,
                    &layout,
                    crate::state::layout::StateDirOrigin::RepositoryLocal,
                    &worker,
                )
            })
            .unwrap()
            .wait()
            .await
        })
    }

    /// The Linux reader needs SQLite memory set up before the process starts
    /// any thread. The test harness always has one, so an in-process read must
    /// refuse there. The daemon integration test covers the Linux read.
    #[cfg(feature = "web")]
    pub(super) fn refused_outside_daemon(
        result: &std::result::Result<
            crate::change_evidence::http_worker::DetachedResponse,
            crate::change_evidence::http_worker::WorkerError,
        >,
    ) -> bool {
        use crate::change_evidence::http_worker::WorkerError;
        use crate::change_evidence::pack_store::passive_db::{PassiveReadError, ScopeCause};
        let refused = matches!(
            result,
            Err(WorkerError::PassiveRead(
                PassiveReadError::ScopeUnavailable(ScopeCause::HeapUnavailable)
            ))
        );
        assert_eq!(refused, cfg!(target_os = "linux"));
        refused
    }

    #[cfg(feature = "web")]
    pub(super) fn response_json(
        result: std::result::Result<
            crate::change_evidence::http_worker::DetachedResponse,
            crate::change_evidence::http_worker::WorkerError,
        >,
    ) -> serde_json::Value {
        serde_json::from_slice(&result.unwrap().into_bytes()).unwrap()
    }

    #[cfg(feature = "web")]
    pub(super) fn assert_restricted_response(
        body: &serde_json::Value,
        attempt_id: Uuid,
        selected: Option<(&str, &str)>,
    ) {
        assert_eq!(body["schemaVersion"], 1, "{body}");
        assert_eq!(body["git"]["status"], "unavailable", "{body}");
        assert_eq!(body["git"]["reasonCode"], "git-files-unavailable", "{body}");
        assert_eq!(
            body["baselineCandidates"]["status"], "unavailable",
            "{body}"
        );
        assert_eq!(
            body["baselineCandidates"]["reasonCode"], "candidates-unavailable",
            "{body}"
        );
        assert_eq!(body["comparison"]["status"], "unavailable", "{body}");
        assert_eq!(
            body["comparison"]["reasonCode"], "live-proof-unavailable",
            "{body}"
        );
        assert_eq!(body["verification"]["status"], "recorded", "{body}");
        let attempts = body["verification"]["attempts"]
            .as_array()
            .expect("verification attempts array");
        assert_eq!(attempts.len(), 1, "{body}");
        assert_eq!(
            attempts[0]["attemptId"],
            attempt_id.hyphenated().to_string(),
            "{body}"
        );
        assert_eq!(attempts[0]["attemptKind"], "refused", "{body}");
        assert_eq!(attempts[0]["state"], "refused", "{body}");
        match selected {
            Some((name, digest)) => {
                assert_eq!(body["baselineName"], name, "{body}");
                assert_eq!(body["baselineDigest"], digest, "{body}");
            }
            None => {
                assert!(body.get("baselineName").is_none(), "{body}");
                assert!(body.get("baselineDigest").is_none(), "{body}");
            }
        }
    }

    #[cfg(feature = "web")]
    pub(super) fn assert_zero_forbidden_queries() {
        let counts = crate::change_evidence::pack_store::passive_db::forbidden_query_probe_counts();
        assert_eq!(
            (
                counts.candidates,
                counts.selection,
                counts.prepared,
                counts.pair_git,
                counts.recheck,
            ),
            (0, 0, 0, 0, 0),
            "forbidden attestation queries ran on the history-only path"
        );
    }

    #[cfg(feature = "web")]
    pub(super) fn reset_evidence_probes() {
        crate::change_evidence::pack_store::passive_db::reset_snapshot_probe();
        crate::change_evidence::pack_store::passive_db::reset_forbidden_query_probe();
    }

    pub(super) fn init_repo(root: &Path) {
        git(
            root,
            &["init", "--quiet", "--object-format=sha1", "--template="],
        );
        git(root, &["config", "core.autocrlf", "false"]);
        fs::create_dir_all(root.join(".git/objects/pack")).unwrap();
        fs::create_dir_all(root.join(".ledgerful/state")).unwrap();
    }

    pub(super) fn raw_tree(entries: &[(&str, &[u8], &str)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (mode, name, oid) in entries {
            bytes.extend_from_slice(mode.as_bytes());
            bytes.push(b' ');
            bytes.extend_from_slice(name);
            bytes.push(0);
            let id = ObjectId::from_hex(oid.as_bytes()).unwrap();
            bytes.extend_from_slice(id.as_bytes());
        }
        bytes
    }

    pub(super) fn entry<'a>(
        mode: &'a str,
        name: &'a [u8],
        oid: &'a str,
    ) -> (&'a str, &'a [u8], &'a str) {
        (mode, name, oid)
    }

    pub(super) fn store_tree(root: &Path, entries: &[(&str, &[u8], &str)]) -> String {
        let bytes = raw_tree(entries);
        git_stdin(
            root,
            &["hash-object", "--literally", "-t", "tree", "-w", "--stdin"],
            &bytes,
        )
    }

    pub(super) fn store_commit(
        root: &Path,
        tree: &str,
        parent: Option<&str>,
        message: &str,
    ) -> String {
        let mut body = format!("tree {tree}\n");
        if let Some(parent) = parent {
            body.push_str(&format!("parent {parent}\n"));
        }
        body.push_str(
            "author Fixture Operator <fixture@example.invalid> 1700000000 +0000\n\
             committer Fixture Operator <fixture@example.invalid> 1700000000 +0000\n\n",
        );
        body.push_str(message);
        body.push('\n');
        git_stdin(
            root,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            body.as_bytes(),
        )
    }

    pub(super) fn point_head(root: &Path, commit: &str) {
        let branch = git(root, &["symbolic-ref", "--short", "HEAD"]);
        let target = format!("refs/heads/{branch}");
        git(root, &["update-ref", &target, commit]);
    }

    pub(super) fn special_oid() -> &'static str {
        "abababababababababababababababababababab"
    }

    pub(super) fn open_observation<'a>(
        root: &Path,
        interrupted: &'a AtomicBool,
        memory: &'a crate::change_evidence::buffer::MemoryBudget,
    ) -> Observation<'a> {
        Observation::open(
            root,
            Instant::now() + Duration::from_secs(30),
            interrupted,
            4 * 1024 * 1024,
            64 * 1024 * 1024,
            memory,
        )
        .unwrap()
    }

    pub(super) fn seed_v1_database(root: &Path, head: &str, base: &str) -> PathBuf {
        seed_evidence_database(root, head, base, "seeded", &AttestationEvidence::Ordinary);
        root.join(".ledgerful/state/ledger.db")
    }

    pub(super) fn database_snapshot(path: &Path) -> Vec<String> {
        let conn = Connection::open(path).unwrap();
        let mut statement = conn
            .prepare(
                "SELECT repo_scope,base,baseline_name,baseline_digest,attestation_version,
                        input_identity_json,attestation_digest,observed_at
                 FROM change_evidence_attestations ORDER BY baseline_name",
            )
            .unwrap();
        let rows = statement
            .query_map([], |row| {
                Ok(format!(
                    "{:?}",
                    (
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                    )
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        let prepared = row_count(&conn, "change_evidence_prepared");
        let mut snapshot = rows;
        snapshot.push(format!("prepared={prepared}"));
        snapshot
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
#[serial_test::serial(change_evidence_probe)]
fn prepare_and_server_refuse_before_lookup_when_attestation_context_cannot_be_derived() {
    use derivation_fixtures::*;

    // Observation::attestation_evidence_for_tree accepts ordinary and verified
    // special trees and refuses missing, invalid, unsafe, aliased and capped
    // trees with concrete errors.
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);
    let empty_tree = store_tree(&root, &[]);
    let special_tree = store_tree(&root, &[entry("120000", b"link", special_oid())]);
    let unknown_mode_tree = store_tree(&root, &[entry("100664", b"odd", special_oid())]);
    let long_component = vec![b'a'; 256];
    let long_component_tree = store_tree(&root, &[entry("120000", &long_component, special_oid())]);
    let backslash_tree = store_tree(&root, &[entry("120000", b"bad\\name", special_oid())]);
    let ledgerful_tree = store_tree(&root, &[entry("120000", b".ledgerful", special_oid())]);
    let non_utf8_tree = store_tree(&root, &[entry("120000", &[0xff, b'x'], special_oid())]);
    let alias_tree = store_tree(
        &root,
        &[
            entry("120000", b"Docs", special_oid()),
            entry("120000", b"docs", special_oid()),
        ],
    );
    let leaf_name = vec![b'l'; 255];
    let dir_name = vec![b'd'; 255];
    let mut nested = store_tree(&root, &[entry("120000", &leaf_name, special_oid())]);
    for _ in 0..15 {
        nested = store_tree(&root, &[entry("40000", &dir_name, &nested)]);
    }
    {
        let interrupted = AtomicBool::new(false);
        let memory = crate::change_evidence::buffer::MemoryBudget::new(4 * 1024 * 1024);
        let mut observation = open_observation(&root, &interrupted, &memory);
        assert_eq!(
            observation
                .attestation_evidence_for_tree(oid(BASE), oid(&empty_tree))
                .unwrap(),
            ordinary()
        );
        let observed = observation
            .attestation_evidence_for_tree(oid(BASE), oid(&special_tree))
            .unwrap();
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"ledgerful/change-evidence/opaque-tree-entries/v1\0");
        hasher.update(&1u32.to_be_bytes());
        hasher.update(oid(BASE).as_bytes());
        hasher.update(oid(&special_tree).as_bytes());
        hasher.update(&1u64.to_be_bytes());
        hasher.update(&4u64.to_be_bytes());
        hasher.update(b"link");
        hasher.update(&0o120000u32.to_be_bytes());
        hasher.update(oid(special_oid()).as_bytes());
        assert_eq!(
            observed,
            AttestationEvidence::Opaque {
                base: oid(BASE),
                tree: oid(&special_tree),
                count: 1,
                commitment: *hasher.finalize().as_bytes(),
            }
        );
        assert_eq!(
            observation
                .attestation_evidence_for_tree(
                    oid(BASE),
                    oid("5555555555555555555555555555555555555555")
                )
                .err(),
            Some("missing-object")
        );
        assert_eq!(
            observation
                .attestation_evidence_for_tree(oid(BASE), oid(&unknown_mode_tree))
                .err(),
            Some("unsupported-tree-mode")
        );
        assert_eq!(
            observation
                .attestation_evidence_for_tree(oid(BASE), oid(&long_component_tree))
                .err(),
            Some("unsupported-tree-path")
        );
        assert_eq!(
            observation
                .attestation_evidence_for_tree(oid(BASE), oid(&nested))
                .err(),
            Some("tree-path-cap")
        );
        for tree in [&backslash_tree, &ledgerful_tree, &non_utf8_tree] {
            assert_eq!(
                observation
                    .attestation_evidence_for_tree(oid(BASE), oid(tree))
                    .err(),
                Some("unsupported-tree-path")
            );
        }
        assert_eq!(
            observation
                .attestation_evidence_for_tree(oid(BASE), oid(&alias_tree))
                .err(),
            Some("tree-path-alias")
        );
    }

    // prepare_in_phase refuses underivable parent trees before opening the
    // store, leaving the seeded v1 row byte-identical.
    let dir = tempfile::tempdir().unwrap();
    let fixture = physical_root(&dir);
    let root = fixture.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    init_repo(&root);
    let valid_tree = store_tree(&root, &[]);
    let unknown_mode_tree = store_tree(&root, &[entry("100664", b"odd", special_oid())]);
    let long_component = vec![b'a'; 256];
    let long_component_tree = store_tree(&root, &[entry("120000", &long_component, special_oid())]);
    let backslash_tree = store_tree(&root, &[entry("120000", b"bad\\name", special_oid())]);
    let ledgerful_tree = store_tree(&root, &[entry("120000", b".ledgerful", special_oid())]);
    let non_utf8_tree = store_tree(&root, &[entry("120000", &[0xff, b'x'], special_oid())]);
    let special_alias_tree = store_tree(
        &root,
        &[
            entry("120000", b"Docs", special_oid()),
            entry("100644", b"docs", special_oid()),
        ],
    );
    let leaf_name = vec![b'l'; 255];
    let dir_name = vec![b'd'; 255];
    let mut nested = store_tree(&root, &[entry("120000", &leaf_name, special_oid())]);
    for _ in 0..15 {
        nested = store_tree(&root, &[entry("40000", &dir_name, &nested)]);
    }
    let seed_base = store_commit(&root, &valid_tree, None, "seed base");
    let seed_head = store_commit(&root, &valid_tree, Some(&seed_base), "seed head");
    let db_path = seed_v1_database(&root, &seed_head, &seed_base);
    let before = database_snapshot(&db_path);
    let layout = Layout::new(camino::Utf8Path::from_path(&root).unwrap());
    let malformed_cases = [
        (
            "missing",
            "5555555555555555555555555555555555555555".to_owned(),
        ),
        ("unknown-mode", unknown_mode_tree.clone()),
        ("overlong-component", long_component_tree.clone()),
        ("total-path-cap", nested.clone()),
        ("backslash", backslash_tree.clone()),
        (".ledgerful", ledgerful_tree.clone()),
        ("non-utf8", non_utf8_tree.clone()),
        ("special-alias", special_alias_tree.clone()),
    ];
    for (label, parent_tree) in malformed_cases {
        let base = store_commit(&root, &parent_tree, None, "base");
        let head = store_commit(&root, &valid_tree, Some(&base), "head");
        point_head(&root, &head);
        crate::change_evidence::pack_store::reset_baseline_store_open_probe();
        let mut facts = baseline_producer::BaselineFacts::default();
        let result = baseline_producer::prepare(
            &layout,
            crate::state::layout::StateDirOrigin::RepositoryLocal,
            "seeded",
            &mut facts,
        );
        let Err(reasons) = result else {
            panic!("{label} must refuse before lookup");
        };
        assert_eq!(reasons, vec!["pair-unavailable".to_owned()], "{label}");
        assert_eq!(
            crate::change_evidence::pack_store::baseline_store_open_probe_count(),
            0,
            "{label}"
        );
        assert_eq!(database_snapshot(&db_path), before, "{label}");
    }

    // The HTTP response path derives parent evidence before the first passive
    // snapshot. A non-budget derivation failure reads only scoped attempt
    // history; the three attestation-dependent sections stay unavailable.
    #[cfg(feature = "web")]
    {
        let dir = tempfile::tempdir().unwrap();
        let fixture = physical_root(&dir);
        let root = fixture.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        init_repo(&root);
        let valid_tree = store_tree(&root, &[]);
        let overlong = store_tree(&root, &[entry("120000", &[b'a'; 256], special_oid())]);
        let base = store_commit(&root, &overlong, None, "base");
        let head = store_commit(&root, &valid_tree, Some(&base), "head");
        point_head(&root, &head);
        let seeded = seed_evidence_database(
            &root,
            &head,
            &base,
            "seeded",
            &AttestationEvidence::Ordinary,
        );
        let layout = Layout::new(camino::Utf8Path::from_path(&root).unwrap());
        let query = crate::change_evidence::http_query::ChangeEvidenceQuery {
            repo_scope: seeded.scope,
            head: oid(&head),
            base: oid(&base),
            baseline_name: None,
            baseline_digest: None,
        };
        assert_eq!(
            crate::change_evidence::pack_store::passive_db::snapshot_probe_positive_control(),
            1
        );
        reset_evidence_probes();
        let result = run_read_response(layout, query);
        if refused_outside_daemon(&result) {
            return;
        }
        let body = response_json(result);
        assert_restricted_response(&body, seeded.attempt_id, None);
        assert_eq!(
            crate::change_evidence::pack_store::passive_db::snapshot_probe_count(),
            1
        );
        assert_zero_forbidden_queries();
    }
}

#[cfg(all(feature = "web", any(windows, target_os = "linux")))]
#[test]
#[serial_test::serial(change_evidence_probe)]
fn restricted_history_reads_keep_attempts_and_run_no_forbidden_queries() {
    use derivation_fixtures::*;

    let dir = tempfile::tempdir().unwrap();
    let fixture = physical_root(&dir);
    let root = fixture.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    init_repo(&root);
    let valid_tree = store_tree(&root, &[]);
    let spaced_tree = store_tree(&root, &[entry("100644", b"with space.txt", special_oid())]);
    let alias_tree = store_tree(
        &root,
        &[
            entry("100644", b"Docs.txt", special_oid()),
            entry("100644", b"docs.txt", special_oid()),
        ],
    );
    let many_names: Vec<String> = (0..=4096).map(|index| format!("f{index:04}")).collect();
    let many_entries: Vec<(&str, &[u8], &str)> = many_names
        .iter()
        .map(|name| ("100644", name.as_bytes(), special_oid()))
        .collect();
    let many_tree = store_tree(&root, &many_entries);
    let mut deep_tree = store_tree(&root, &[entry("100644", b"leaf.txt", special_oid())]);
    for index in 0..36 {
        let name = format!("d{index:02}");
        deep_tree = store_tree(&root, &[entry("40000", name.as_bytes(), &deep_tree)]);
    }
    let missing_tree = "5555555555555555555555555555555555555555".to_owned();
    let long_component = vec![b'a'; 256];
    let overlong_tree = store_tree(&root, &[entry("120000", &long_component, special_oid())]);
    let backslash_tree = store_tree(&root, &[entry("120000", b"bad\\name", special_oid())]);
    let ledgerful_tree = store_tree(&root, &[entry("120000", b".ledgerful", special_oid())]);
    let non_utf8_tree = store_tree(&root, &[entry("120000", &[0xff, b'x'], special_oid())]);
    let leaf_name = vec![b'l'; 255];
    let dir_name = vec![b'd'; 255];
    let mut total_path_tree = store_tree(&root, &[entry("120000", &leaf_name, special_oid())]);
    for _ in 0..15 {
        total_path_tree = store_tree(&root, &[entry("40000", &dir_name, &total_path_tree)]);
    }
    let special_alias_tree = store_tree(
        &root,
        &[
            entry("120000", b"Docs", special_oid()),
            entry("100644", b"docs", special_oid()),
        ],
    );
    let parent_trees = [
        ("spaced", spaced_tree),
        ("case-alias", alias_tree),
        ("too-many-entries", many_tree),
        ("too-deep", deep_tree),
        ("missing-tree", missing_tree),
        ("overlong-special", overlong_tree),
        ("backslash-special", backslash_tree),
        ("ledgerful-special", ledgerful_tree),
        ("non-utf8-special", non_utf8_tree),
        ("total-path-special", total_path_tree),
        ("special-alias", special_alias_tree),
    ];
    let layout = Layout::new(camino::Utf8Path::from_path(&root).unwrap());

    // Positive control: a full read runs the attestation-backed queries that
    // the restricted history path must never touch.
    let control_base = store_commit(&root, &valid_tree, None, "control base");
    let control_head = store_commit(&root, &valid_tree, Some(&control_base), "control head");
    point_head(&root, &control_head);
    let control = seed_evidence_database(
        &root,
        &control_head,
        &control_base,
        "control",
        &AttestationEvidence::Ordinary,
    );
    reset_evidence_probes();
    let first_read = run_read_response(
        layout.clone(),
        crate::change_evidence::http_query::ChangeEvidenceQuery {
            repo_scope: control.scope,
            head: oid(&control_head),
            base: oid(&control_base),
            baseline_name: Some("control".to_owned()),
            baseline_digest: Some(control.digest.clone()),
        },
    );
    if refused_outside_daemon(&first_read) {
        return;
    }
    let control_body = response_json(first_read);
    assert_eq!(control_body["verification"]["status"], "recorded");
    assert_eq!(control_body["baselineCandidates"]["status"], "ready");
    let counts = crate::change_evidence::pack_store::passive_db::forbidden_query_probe_counts();
    assert!(counts.candidates >= 1 && counts.selection >= 1);
    assert!(counts.prepared >= 1 && counts.recheck >= 1);
    reset_evidence_probes();
    let _control_pair_git = response_json(run_read_response(
        layout.clone(),
        crate::change_evidence::http_query::ChangeEvidenceQuery {
            repo_scope: control.scope,
            head: oid(&control_head),
            base: oid(&control_base),
            baseline_name: None,
            baseline_digest: None,
        },
    ));
    let counts = crate::change_evidence::pack_store::passive_db::forbidden_query_probe_counts();
    assert!(counts.pair_git >= 1 && counts.candidates >= 1);

    let mut restricted_shapes = Vec::new();
    for (index, (label, parent_tree)) in parent_trees.into_iter().enumerate() {
        let base = store_commit(&root, &parent_tree, None, "base");
        let head = store_commit(&root, &valid_tree, Some(&base), "head");
        point_head(&root, &head);
        let name = format!("case{index}");
        let seeded =
            seed_evidence_database(&root, &head, &base, &name, &AttestationEvidence::Ordinary);
        for selected in [None, Some((name.clone(), seeded.digest.clone()))] {
            reset_evidence_probes();
            let query = crate::change_evidence::http_query::ChangeEvidenceQuery {
                repo_scope: seeded.scope,
                head: oid(&head),
                base: oid(&base),
                baseline_name: selected.as_ref().map(|(name, _)| name.clone()),
                baseline_digest: selected.as_ref().map(|(_, digest)| digest.clone()),
            };
            let body = response_json(run_read_response(layout.clone(), query));
            assert_restricted_response(
                &body,
                seeded.attempt_id,
                selected
                    .as_ref()
                    .map(|(name, digest)| (name.as_str(), digest.as_str())),
            );
            assert_eq!(
                crate::change_evidence::pack_store::passive_db::snapshot_probe_count(),
                1,
                "{label} selected={}",
                selected.is_some()
            );
            assert_zero_forbidden_queries();
            restricted_shapes.push((
                label,
                selected.is_some(),
                body["git"].clone(),
                body["baselineCandidates"].clone(),
                body["comparison"].clone(),
                body["verification"]["status"].clone(),
                body["verification"]["attempts"][0]["attemptKind"].clone(),
                body["verification"]["attempts"][0]["state"].clone(),
            ));
        }
    }
    let first = restricted_shapes.first().unwrap();
    for shape in &restricted_shapes {
        assert_eq!(
            (&shape.2, &shape.3, &shape.4, &shape.5, &shape.6, &shape.7),
            (&first.2, &first.3, &first.4, &first.5, &first.6, &first.7),
            "{} selected={} differs from the restricted shape",
            shape.0,
            shape.1
        );
    }
}

#[cfg(all(feature = "web", any(windows, target_os = "linux")))]
#[test]
#[serial_test::serial(change_evidence_probe)]
fn full_reads_drive_query_probe_and_ordinary_and_v2_reads_still_pass() {
    use derivation_fixtures::*;

    let dir = tempfile::tempdir().unwrap();
    let fixture = physical_root(&dir);
    let root = fixture.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    init_repo(&root);
    let empty_tree = store_tree(&root, &[]);
    let ordinary_base = store_commit(&root, &empty_tree, None, "ordinary base");
    let ordinary_head = store_commit(&root, &empty_tree, Some(&ordinary_base), "ordinary head");
    point_head(&root, &ordinary_head);
    let ordinary = seed_evidence_database(
        &root,
        &ordinary_head,
        &ordinary_base,
        "ordinary",
        &AttestationEvidence::Ordinary,
    );
    let special_tree = store_tree(&root, &[entry("120000", b"link", special_oid())]);
    let opaque_base = store_commit(&root, &special_tree, None, "opaque base");
    let opaque_head = store_commit(&root, &empty_tree, Some(&opaque_base), "opaque head");
    let opaque_evidence = {
        let interrupted = AtomicBool::new(false);
        let memory = crate::change_evidence::buffer::MemoryBudget::new(4 * 1024 * 1024);
        let mut observation = open_observation(&root, &interrupted, &memory);
        observation
            .attestation_evidence_for_tree(oid(&opaque_base), oid(&special_tree))
            .unwrap()
    };
    assert!(matches!(
        opaque_evidence,
        AttestationEvidence::Opaque { count: 1, .. }
    ));
    let opaque = seed_evidence_database(
        &root,
        &opaque_head,
        &opaque_base,
        "opaque",
        &opaque_evidence,
    );
    assert_eq!(ordinary.scope, opaque.scope);
    let layout = Layout::new(camino::Utf8Path::from_path(&root).unwrap());

    // Positive control: a full read with a selected baseline runs the
    // attestation-backed candidates, selection, prepared and recheck queries.
    reset_evidence_probes();
    let first_read = run_read_response(
        layout.clone(),
        crate::change_evidence::http_query::ChangeEvidenceQuery {
            repo_scope: ordinary.scope,
            head: oid(&ordinary_head),
            base: oid(&ordinary_base),
            baseline_name: Some("ordinary".to_owned()),
            baseline_digest: Some(ordinary.digest.clone()),
        },
    );
    if refused_outside_daemon(&first_read) {
        return;
    }
    let selected_ordinary = response_json(first_read);
    assert_eq!(selected_ordinary["verification"]["status"], "recorded");
    assert_eq!(
        selected_ordinary["verification"]["attempts"][0]["attemptId"],
        ordinary.attempt_id.hyphenated().to_string()
    );
    assert_eq!(selected_ordinary["baselineCandidates"]["status"], "ready");
    assert_eq!(
        selected_ordinary["baselineCandidates"]["items"][0]["name"],
        "ordinary"
    );
    assert_eq!(selected_ordinary["git"]["status"], "partial");
    assert_eq!(selected_ordinary["comparison"]["status"], "unavailable");
    let counts = crate::change_evidence::pack_store::passive_db::forbidden_query_probe_counts();
    assert_eq!(counts.candidates, 1);
    assert_eq!(counts.selection, 1);
    assert_eq!(counts.prepared, 1);
    assert_eq!(counts.recheck, 1);
    assert_eq!(counts.pair_git, 0);
    assert_eq!(
        crate::change_evidence::pack_store::passive_db::snapshot_probe_count(),
        1
    );

    // A full read without a selected baseline reaches the pair-Git lookup.
    reset_evidence_probes();
    let unselected_ordinary = response_json(run_read_response(
        layout.clone(),
        crate::change_evidence::http_query::ChangeEvidenceQuery {
            repo_scope: ordinary.scope,
            head: oid(&ordinary_head),
            base: oid(&ordinary_base),
            baseline_name: None,
            baseline_digest: None,
        },
    ));
    assert_eq!(unselected_ordinary["verification"]["status"], "recorded");
    assert_eq!(unselected_ordinary["baselineCandidates"]["status"], "ready");
    assert_eq!(unselected_ordinary["git"]["status"], "partial");
    assert_eq!(
        unselected_ordinary["comparison"]["status"],
        "selection-required"
    );
    let counts = crate::change_evidence::pack_store::passive_db::forbidden_query_probe_counts();
    assert_eq!(counts.candidates, 1);
    assert_eq!(counts.selection, 0);
    assert_eq!(counts.prepared, 0);
    assert_eq!(counts.recheck, 0);
    assert_eq!(counts.pair_git, 1);

    // A verified v2 attestation is accepted by the same full read.
    point_head(&root, &opaque_head);
    reset_evidence_probes();
    let selected_opaque = response_json(run_read_response(
        layout.clone(),
        crate::change_evidence::http_query::ChangeEvidenceQuery {
            repo_scope: opaque.scope,
            head: oid(&opaque_head),
            base: oid(&opaque_base),
            baseline_name: Some("opaque".to_owned()),
            baseline_digest: Some(opaque.digest.clone()),
        },
    ));
    assert_eq!(selected_opaque["verification"]["status"], "recorded");
    assert_eq!(
        selected_opaque["verification"]["attempts"][0]["attemptId"],
        opaque.attempt_id.hyphenated().to_string()
    );
    assert_eq!(selected_opaque["baselineCandidates"]["status"], "ready");
    assert_eq!(
        selected_opaque["baselineCandidates"]["items"][0]["name"],
        "opaque"
    );
    assert_eq!(selected_opaque["git"]["status"], "partial");
    assert_eq!(selected_opaque["comparison"]["status"], "unavailable");
    let counts = crate::change_evidence::pack_store::passive_db::forbidden_query_probe_counts();
    assert_eq!(counts.candidates, 1);
    assert_eq!(counts.selection, 1);
    assert_eq!(counts.prepared, 1);
    assert_eq!(counts.recheck, 1);
    assert_eq!(counts.pair_git, 0);
}

#[cfg(all(feature = "web", any(windows, target_os = "linux")))]
#[test]
#[serial_test::serial(change_evidence_probe)]
fn budget_refusal_and_foreign_scope_keep_passive_request_boundaries() {
    use derivation_fixtures::*;

    let dir = tempfile::tempdir().unwrap();
    let fixture = physical_root(&dir);
    let root = fixture.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    init_repo(&root);
    let empty_tree = store_tree(&root, &[]);
    let ordinary_base = store_commit(&root, &empty_tree, None, "ordinary base");
    let ordinary_head = store_commit(&root, &empty_tree, Some(&ordinary_base), "ordinary head");
    point_head(&root, &ordinary_head);
    let ordinary = seed_evidence_database(
        &root,
        &ordinary_head,
        &ordinary_base,
        "ordinary",
        &AttestationEvidence::Ordinary,
    );

    // A strict tree whose path-length work exceeds the request work cap while
    // staying under the entry, depth, path and tree-byte caps.
    let leaf_names: Vec<String> = (0..300)
        .map(|index| format!("f{index:04}{}", "b".repeat(165)))
        .collect();
    let leaf_entries: Vec<(&str, &[u8], &str)> = leaf_names
        .iter()
        .map(|name| ("100644", name.as_bytes(), special_oid()))
        .collect();
    let mut deep_work_tree = store_tree(&root, &leaf_entries);
    let deep_component = "d".repeat(250);
    for _ in 0..12 {
        deep_work_tree = store_tree(
            &root,
            &[entry("40000", deep_component.as_bytes(), &deep_work_tree)],
        );
    }
    let budget_base = store_commit(&root, &deep_work_tree, None, "budget base");
    let budget_head = store_commit(&root, &empty_tree, Some(&budget_base), "budget head");
    let budget = seed_evidence_database(
        &root,
        &budget_head,
        &budget_base,
        "budget",
        &AttestationEvidence::Ordinary,
    );
    let overlong = store_tree(&root, &[entry("120000", &[b'a'; 256], special_oid())]);
    let restricted_base = store_commit(&root, &overlong, None, "restricted base");
    let restricted_head = store_commit(
        &root,
        &empty_tree,
        Some(&restricted_base),
        "restricted head",
    );
    let restricted = seed_evidence_database(
        &root,
        &restricted_head,
        &restricted_base,
        "restricted",
        &AttestationEvidence::Ordinary,
    );
    let layout = Layout::new(camino::Utf8Path::from_path(&root).unwrap());

    reset_evidence_probes();
    let budget_result = run_read_response(
        layout.clone(),
        crate::change_evidence::http_query::ChangeEvidenceQuery {
            repo_scope: budget.scope,
            head: oid(&budget_head),
            base: oid(&budget_base),
            baseline_name: None,
            baseline_digest: None,
        },
    );
    assert!(matches!(
        budget_result,
        Err(
            crate::change_evidence::http_worker::WorkerError::PassiveRead(
                crate::change_evidence::pack_store::passive_db::PassiveReadError::RequestBudget
            )
        )
    ));
    assert_eq!(
        crate::change_evidence::pack_store::passive_db::snapshot_probe_count(),
        0
    );
    assert_zero_forbidden_queries();

    let foreign_scope = Uuid::parse_str("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb").unwrap();
    for (label, scope, head, base) in [
        (
            "full",
            foreign_scope,
            ordinary_head.as_str(),
            ordinary_base.as_str(),
        ),
        (
            "history",
            foreign_scope,
            restricted_head.as_str(),
            restricted_base.as_str(),
        ),
    ] {
        reset_evidence_probes();
        let result = run_read_response(
            layout.clone(),
            crate::change_evidence::http_query::ChangeEvidenceQuery {
                repo_scope: scope,
                head: oid(head),
                base: oid(base),
                baseline_name: None,
                baseline_digest: None,
            },
        );
        if refused_outside_daemon(&result) {
            continue;
        }
        assert!(
            matches!(
                result,
                Err(
                    crate::change_evidence::http_worker::WorkerError::PassiveRead(
                        crate::change_evidence::pack_store::passive_db::PassiveReadError::PairNotFound
                    )
                )
            ),
            "{label} foreign scope must be refused"
        );
        assert_eq!(
            crate::change_evidence::pack_store::passive_db::snapshot_probe_count(),
            1,
            "{label}"
        );
        assert_zero_forbidden_queries();
    }
    assert_eq!(ordinary.scope, restricted.scope);
}
