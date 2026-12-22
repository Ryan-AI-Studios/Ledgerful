//! Versioned baseline attestation encoding and verification.
//!
//! Ordinary baselines keep the existing v1 identity bytes and content digest.
//! Baselines with opaque tree entries use a bounded canonical v2 envelope and
//! a domain-separated digest over those exact bytes. Readers require an
//! explicit expected evidence value; there is no absent-row or ordinary
//! fallback.

use super::{
    EvidenceStorageError as E, ExactPreparedKey, Result, integer, sql_error, text,
    writes::{VerifiedBaseline, WriteError, content_digest},
};
use crate::change_evidence::opaque::AttestationEvidence;
use crate::commands::baseline::BaselineIdentity;
use crate::commands::baseline::identity::canonical_identity_json;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

pub(crate) const ORDINARY_ATTESTATION_VERSION: i64 = 1;
pub(crate) const OPAQUE_ATTESTATION_VERSION: i64 = 2;
pub(crate) const OPAQUE_POLICY_VERSION: u32 = 1;
pub(crate) const MAX_ATTESTATION_ENVELOPE_BYTES: usize = 32 * 1024;
const OPAQUE_ATTESTATION_DOMAIN: &[u8] =
    b"ledgerful change-evidence opaque attestation envelope v2\0";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpaqueAttestationEnvelope {
    envelope_version: u32,
    policy_version: u32,
    identity: BaselineIdentity,
    base: String,
    tree: String,
    entry_count: u64,
    entry_commitment: String,
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn opaque_attestation_digest(envelope_json: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(OPAQUE_ATTESTATION_DOMAIN);
    hasher.update(envelope_json.as_bytes());
    format!("blake3:{}", hasher.finalize().to_hex())
}

pub(crate) fn encode_attestation(
    baseline: &VerifiedBaseline,
    evidence: &AttestationEvidence,
) -> Result<(i64, String, String)> {
    match evidence {
        AttestationEvidence::Ordinary => {
            let identity_json = baseline.identity_json().to_owned();
            let digest = content_digest(&identity_json);
            Ok((ORDINARY_ATTESTATION_VERSION, identity_json, digest))
        }
        AttestationEvidence::Opaque {
            base,
            tree,
            count,
            commitment,
        } => {
            let count = u64::try_from(*count).map_err(|_| E::InvalidInput)?;
            if count == 0 {
                return Err(E::InvalidInput);
            }
            let identity_json = baseline.identity_json();
            let canonical = canonical_identity_json(baseline.identity()).map_err(|_| E::Corrupt)?;
            if canonical != identity_json {
                return Err(E::Corrupt);
            }
            let envelope = OpaqueAttestationEnvelope {
                envelope_version: u32::try_from(OPAQUE_ATTESTATION_VERSION)
                    .map_err(|_| E::Corrupt)?,
                policy_version: OPAQUE_POLICY_VERSION,
                identity: baseline.identity().clone(),
                base: base.to_string(),
                tree: tree.to_string(),
                entry_count: count,
                entry_commitment: format!(
                    "blake3:{}",
                    blake3::Hash::from_bytes(*commitment).to_hex()
                ),
            };
            let envelope_json = serde_json::to_string(&envelope).map_err(|_| E::InvalidInput)?;
            if envelope_json.len() > MAX_ATTESTATION_ENVELOPE_BYTES {
                return Err(E::PayloadOverBudget);
            }
            let digest = opaque_attestation_digest(&envelope_json);
            Ok((OPAQUE_ATTESTATION_VERSION, envelope_json, digest))
        }
    }
}

pub(crate) fn verify_attestation_v1(
    version: i64,
    input_identity_json: &str,
    digest: &str,
    baseline_identity_json: &str,
    expected_digest: &str,
) -> Result<()> {
    if version != ORDINARY_ATTESTATION_VERSION
        || input_identity_json != baseline_identity_json
        || digest != expected_digest
    {
        return Err(E::Corrupt);
    }
    Ok(())
}

pub(crate) fn validate_stored_attestation(
    version: i64,
    input_identity_json: &str,
    digest: &str,
    key_base: &str,
    baseline: &VerifiedBaseline,
    expected: &AttestationEvidence,
) -> Result<()> {
    match expected {
        AttestationEvidence::Ordinary => {
            let expected_digest = content_digest(baseline.identity_json());
            verify_attestation_v1(
                version,
                input_identity_json,
                digest,
                baseline.identity_json(),
                &expected_digest,
            )
        }
        AttestationEvidence::Opaque {
            base,
            tree,
            count,
            commitment,
        } => {
            if version != OPAQUE_ATTESTATION_VERSION
                || *count == 0
                || input_identity_json.len() > MAX_ATTESTATION_ENVELOPE_BYTES
            {
                return Err(E::Corrupt);
            }
            let envelope: OpaqueAttestationEnvelope =
                serde_json::from_str(input_identity_json).map_err(|_| E::Corrupt)?;
            if serde_json::to_string(&envelope).map_err(|_| E::Corrupt)? != input_identity_json {
                return Err(E::Corrupt);
            }
            let canonical = canonical_identity_json(&envelope.identity).map_err(|_| E::Corrupt)?;
            if canonical != baseline.identity_json()
                || envelope.identity != *baseline.identity()
                || i64::from(envelope.envelope_version) != OPAQUE_ATTESTATION_VERSION
                || envelope.policy_version != OPAQUE_POLICY_VERSION
            {
                return Err(E::Corrupt);
            }
            let expected_base = base.to_string();
            let expected_tree = tree.to_string();
            let expected_commitment =
                format!("blake3:{}", blake3::Hash::from_bytes(*commitment).to_hex());
            let expected_count = u64::try_from(*count).map_err(|_| E::Corrupt)?;
            if !lower_hex(&envelope.base, 40)
                || !lower_hex(&envelope.tree, 40)
                || envelope.base != key_base
                || envelope.base != expected_base
                || envelope.tree != expected_tree
                || envelope.entry_count != expected_count
                || envelope.entry_commitment != expected_commitment
                || !envelope
                    .entry_commitment
                    .strip_prefix("blake3:")
                    .is_some_and(|hex| lower_hex(hex, 64))
                || digest != opaque_attestation_digest(input_identity_json)
            {
                return Err(E::Corrupt);
            }
            Ok(())
        }
    }
}

pub(crate) fn read_attestation(
    conn: &Connection,
    scope: &str,
    key: &ExactPreparedKey<'_>,
    baseline: &VerifiedBaseline,
    expected: &AttestationEvidence,
) -> std::result::Result<Option<DateTime<Utc>>, WriteError> {
    let envelope_cap =
        i64::try_from(MAX_ATTESTATION_ENVELOPE_BYTES).map_err(|_| WriteError::Corrupt)?;
    let mut statement = conn
        .prepare(
            "SELECT attestation_version,
                CASE WHEN typeof(input_identity_json)='text'
                          AND octet_length(input_identity_json) BETWEEN 1 AND ?5
                     THEN input_identity_json END,
                CASE WHEN typeof(attestation_digest)='text' AND octet_length(attestation_digest)=71
                     THEN attestation_digest END,
                CASE WHEN typeof(observed_at)='text' AND octet_length(observed_at) BETWEEN 1 AND 64
                     THEN observed_at END
         FROM change_evidence_attestations
         WHERE repo_scope=?1 AND base=?2 AND baseline_name=?3 AND baseline_digest=?4",
        )
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![
            scope,
            key.base,
            key.baseline_name,
            key.baseline_digest,
            envelope_cap
        ])
        .map_err(sql_error)?;
    let Some(row) = rows.next().map_err(sql_error)? else {
        return Ok(None);
    };
    baseline.require_attestable(key)?;
    let version = integer(row, 0)?;
    let input_identity_json = text(row, 1)?;
    let digest = text(row, 2)?;
    validate_stored_attestation(
        version,
        input_identity_json,
        digest,
        key.base,
        baseline,
        expected,
    )?;
    let observed_raw = text(row, 3)?;
    if !(1..=64).contains(&observed_raw.len()) {
        return Err(WriteError::from(E::Corrupt));
    }
    let observed = DateTime::parse_from_rfc3339(observed_raw)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| WriteError::Corrupt)?;
    if rows.next().map_err(sql_error)?.is_some() {
        return Err(WriteError::from(E::Corrupt));
    }
    Ok(Some(observed))
}

#[cfg(test)]
#[path = "change_evidence_attestation_tests.rs"]
mod tests;
