use crate::ledger::crypto::{CURRENT_LEDGER_SIG_VERSION, LEDGER_SIG_VERSION_V1};
use crate::sync::crypto;
use crate::sync::hlc::HLC;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{Read, Write};

/// Typed parse failure so `sync verify` can classify without scraping `Display`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleParseError {
    UnknownDevice(String),
    SignatureFailed(String),
    IntegrityFailed(String),
    SchemaInvalid(String),
}

impl BundleParseError {
    fn schema(msg: String) -> Self {
        Self::SchemaInvalid(msg)
    }

    fn integrity(msg: String) -> Self {
        Self::IntegrityFailed(msg)
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::UnknownDevice(s)
            | Self::SignatureFailed(s)
            | Self::IntegrityFailed(s)
            | Self::SchemaInvalid(s) => s.as_str(),
        }
    }
}

impl fmt::Display for BundleParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for BundleParseError {}

/// Maximum encrypted/zip payload accepted for team-sync bundles (256 MiB).
/// Transport reads enforce this before decrypt to avoid memory exhaustion.
pub const MAX_BUNDLE_SIZE: usize = 256 * 1024 * 1024;
const MAX_MANIFEST_SIZE: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 1_000_000;
const MAX_TOMBSTONES: usize = 1_000_000;
/// Longest author, in bytes, that is stored from a bundle.
pub const MAX_AUTHOR_LEN: usize = 1024;

#[derive(Debug, Serialize, Deserialize)]
pub struct Bundle {
    pub manifest: Manifest,
    #[serde(with = "serde_base64_64")]
    pub signature: [u8; 64],
    #[serde(with = "serde_base64_32")]
    pub device_pub: [u8; 32],
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Manifest {
    pub version: u32,
    pub device_id: String,
    pub bundle_hlc: HLC,
    pub manifest_sha256: String,
    pub entry_count: usize,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub tombstones: Vec<Tombstone>,
    /// Author and signature version of each entry, by transaction id. It stands
    /// beside the entries, not in them: older versions compute
    /// `manifest_sha256` from the entry fields they know, and they ignore this.
    #[serde(default)]
    pub provenance: BTreeMap<String, Provenance>,
}

/// What a signature needs and [`Entry`] does not carry.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub author: String,
    pub sig_version: u32,
}

impl Provenance {
    /// Checks the values before they are stored. The control characters are
    /// those that a signature refuses.
    pub fn check(&self) -> Result<(), String> {
        if !(LEDGER_SIG_VERSION_V1..=CURRENT_LEDGER_SIG_VERSION).contains(&self.sig_version) {
            return Err(format!(
                "unknown signature version {} (update Ledgerful on this device)",
                self.sig_version
            ));
        }
        if self.author.len() > MAX_AUTHOR_LEN {
            return Err(format!("author is longer than {MAX_AUTHOR_LEN} bytes"));
        }
        if self
            .author
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        {
            return Err("author has control characters".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Tombstone {
    pub tx_id: String,
    pub tombstone_hlc: HLC,
    pub reason: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Entry {
    pub tx_id: String,
    pub category: String,
    pub entry_type: String,
    pub entity: String,
    pub entity_normalized: String,
    pub change_type: String,
    pub summary: String,
    pub reason: String,
    pub is_breaking: bool,
    pub committed_at: chrono::DateTime<chrono::Utc>,
    pub origin: String,
    pub trace_id: Option<String>,
    pub signature: Option<String>,
    pub public_key: Option<String>,
    pub risk: Option<String>,
    pub verification_status: Option<String>,
    pub verification_basis: Option<String>,
    pub outcome_notes: Option<String>,
    pub related_tickets: Option<String>,
    pub entry_hlc: HLC,
}

/// Written extension for new bundles (not OpenPGP — XChaCha20-Poly1305 over zip).
pub const BUNDLE_EXT: &str = "lfbundle";

impl Manifest {
    /// Filename for a newly written bundle. Always `.lfbundle` (legacy `.gpg` dual-read
    /// is transport-only — see [`crate::sync::transport::is_bundle_filename`]).
    pub fn filename(&self) -> String {
        let short_sha = if self.manifest_sha256.len() >= 8 {
            &self.manifest_sha256[..8]
        } else {
            &self.manifest_sha256
        };

        format!("{}-{}.{}", self.bundle_hlc, short_sha, BUNDLE_EXT)
    }
}

impl Bundle {
    /// Build a signed zip. Fills `manifest.manifest_sha256` and `entry_count` in place
    /// so callers can derive the correct [`Manifest::filename`] without rebuilding.
    ///
    /// Signature is over the exact `manifest.json` bytes written into the zip —
    /// do not serialize/sign a second time.
    pub fn build(
        manifest: &mut Manifest,
        sign_key: &SigningKey,
    ) -> Result<(Vec<u8>, [u8; 64]), String> {
        // 1. Calculate manifest_sha256 of entries + tombstones
        let payload = serde_json::json!({
            "entries": manifest.entries,
            "tombstones": manifest.tombstones,
        });
        let payload_json = serde_json::to_vec(&payload)
            .map_err(|e| format!("Failed to serialize payload: {}", e))?;
        let mut hasher = Sha256::new();
        hasher.update(&payload_json);
        manifest.manifest_sha256 = hex::encode(hasher.finalize());
        manifest.entry_count = manifest.entries.len();

        // 2. Serialize manifest to JSON
        let manifest_json = serde_json::to_vec(&manifest)
            .map_err(|e| format!("Failed to serialize manifest: {}", e))?;

        // 3. Sign manifest
        let signature = sign_key.sign(&manifest_json).to_bytes();

        // 4. Create ZIP bundle
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);

            zip.start_file("manifest.json", options)
                .map_err(|e| format!("Failed to start manifest.json: {}", e))?;
            zip.write_all(&manifest_json)
                .map_err(|e| format!("Failed to write manifest.json: {}", e))?;

            zip.start_file("device.sig", options)
                .map_err(|e| format!("Failed to start device.sig: {}", e))?;
            zip.write_all(&signature)
                .map_err(|e| format!("Failed to write device.sig: {}", e))?;

            zip.finish()
                .map_err(|e| format!("Failed to finish ZIP: {}", e))?;
        }

        Ok((buf, signature))
    }

    pub fn parse(
        zip_bytes: &[u8],
        verify_keys: &HashMap<String, [u8; 32]>,
    ) -> Result<Self, BundleParseError> {
        if zip_bytes.len() > MAX_BUNDLE_SIZE {
            return Err(BundleParseError::schema(format!(
                "Bundle exceeds maximum size: {} > {}",
                zip_bytes.len(),
                MAX_BUNDLE_SIZE
            )));
        }

        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes))
            .map_err(|e| BundleParseError::schema(format!("Failed to open ZIP: {}", e)))?;

        // 1. Read raw manifest.json bytes, capped before reading.
        let mut manifest_json = Vec::new();
        {
            let mut manifest_file = archive
                .by_name("manifest.json")
                .map_err(|e| BundleParseError::schema(format!("Missing manifest.json: {}", e)))?;
            if manifest_file.size() > MAX_MANIFEST_SIZE as u64 {
                return Err(BundleParseError::schema(format!(
                    "manifest.json exceeds maximum size: {} > {}",
                    manifest_file.size(),
                    MAX_MANIFEST_SIZE
                )));
            }
            std::io::copy(&mut manifest_file, &mut manifest_json).map_err(|e| {
                BundleParseError::schema(format!("Failed to read manifest.json: {}", e))
            })?;
        }
        if manifest_json.len() > MAX_MANIFEST_SIZE {
            return Err(BundleParseError::schema(format!(
                "manifest.json exceeds maximum size: {} > {}",
                manifest_json.len(),
                MAX_MANIFEST_SIZE
            )));
        }

        // 2. Pre-parse only device_id so we can choose the key before full deserialization.
        let device_id = serde_json::from_slice::<Value>(&manifest_json)
            .map_err(|e| {
                BundleParseError::schema(format!("Failed to pre-parse manifest.json: {}", e))
            })?
            .get("device_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| {
                BundleParseError::schema("manifest.json missing device_id".to_string())
            })?;

        // 3. Read device.sig
        let mut signature = [0u8; 64];
        {
            let mut sig_file = archive
                .by_name("device.sig")
                .map_err(|e| BundleParseError::schema(format!("Missing device.sig: {}", e)))?;
            sig_file.read_exact(&mut signature).map_err(|e| {
                BundleParseError::schema(format!("Failed to read device.sig: {}", e))
            })?;
        }

        // 4. Verify signature on raw manifest bytes before trusting any parsed structure.
        let pub_key_bytes = verify_keys.get(&device_id).ok_or_else(|| {
            BundleParseError::UnknownDevice(format!("Unknown device: {}", device_id))
        })?;
        let verifying_key = VerifyingKey::from_bytes(pub_key_bytes)
            .map_err(|e| BundleParseError::schema(format!("Invalid public key: {}", e)))?;
        let sig = Signature::from_bytes(&signature);
        verifying_key.verify(&manifest_json, &sig).map_err(|e| {
            BundleParseError::SignatureFailed(format!("Signature verification failed: {}", e))
        })?;

        // 5. Only after signature verification succeeds, deserialize the full Manifest.
        let manifest: Manifest = serde_json::from_slice(&manifest_json).map_err(|e| {
            BundleParseError::schema(format!("Failed to parse manifest.json: {}", e))
        })?;

        // 6. Validate deserialized manifest size/integrity bounds.
        if manifest.entries.len() > MAX_ENTRIES {
            return Err(BundleParseError::schema(format!(
                "entries count {} exceeds maximum {}",
                manifest.entries.len(),
                MAX_ENTRIES
            )));
        }
        if manifest.tombstones.len() > MAX_TOMBSTONES {
            return Err(BundleParseError::schema(format!(
                "tombstones count {} exceeds maximum {}",
                manifest.tombstones.len(),
                MAX_TOMBSTONES
            )));
        }
        if manifest.provenance.len() > MAX_ENTRIES {
            return Err(BundleParseError::schema(format!(
                "provenance count {} exceeds maximum {}",
                manifest.provenance.len(),
                MAX_ENTRIES
            )));
        }
        if manifest.entry_count != manifest.entries.len() {
            return Err(BundleParseError::integrity(format!(
                "entry_count mismatch: declared {}, actual {}",
                manifest.entry_count,
                manifest.entries.len()
            )));
        }

        // 7. Verify manifest SHA-256
        let payload = serde_json::json!({
            "entries": manifest.entries,
            "tombstones": manifest.tombstones,
        });
        let payload_json = serde_json::to_vec(&payload)
            .map_err(|e| BundleParseError::schema(format!("Failed to serialize payload: {}", e)))?;
        let mut hasher = Sha256::new();
        hasher.update(&payload_json);
        let calculated_sha = hex::encode(hasher.finalize());
        if manifest.manifest_sha256 != calculated_sha {
            return Err(BundleParseError::integrity(format!(
                "Manifest SHA-256 mismatch: expected {}, got {}",
                manifest.manifest_sha256, calculated_sha
            )));
        }

        Ok(Bundle {
            manifest,
            signature,
            device_pub: *pub_key_bytes,
        })
    }

    pub fn encrypt(zip_bytes: &[u8], secret: &[u8]) -> Result<Vec<u8>, String> {
        use rand::Rng;
        let mut salt = [0u8; 16];
        rand::rng().fill_bytes(&mut salt);

        let bundle_key = crypto::derive_bundle_key(secret, &salt)?;

        let mut nonce = [0u8; 24];
        rand::rng().fill_bytes(&mut nonce);

        let aad: Vec<u8> = salt.iter().copied().chain(nonce.iter().copied()).collect();
        let (ciphertext, tag) = crypto::seal(zip_bytes, &bundle_key, &nonce, &aad)?;

        let mut result = Vec::with_capacity(16 + 24 + ciphertext.len() + 16);
        result.extend_from_slice(&salt);
        result.extend_from_slice(&nonce);
        result.extend_from_slice(&ciphertext);
        result.extend_from_slice(&tag);

        Ok(result)
    }

    pub fn decrypt(ciphertext: &[u8], secret: &[u8]) -> Result<Vec<u8>, String> {
        if ciphertext.len() < 16 + 24 + 16 {
            return Err("Ciphertext too short".to_string());
        }

        let salt = &ciphertext[0..16];
        let nonce = &ciphertext[16..40];
        let tag_pos = ciphertext.len() - 16;
        let ct = &ciphertext[40..tag_pos];
        let tag = &ciphertext[tag_pos..];

        let bundle_key = crypto::derive_bundle_key(secret, salt)?;

        let mut tag_bytes = [0u8; 16];
        tag_bytes.copy_from_slice(tag);

        let mut nonce_bytes = [0u8; 24];
        nonce_bytes.copy_from_slice(nonce);

        let aad: Vec<u8> = salt.iter().copied().chain(nonce.iter().copied()).collect();
        let decrypted = crypto::open(ct, &tag_bytes, &bundle_key, &nonce_bytes, &aad)?;

        Ok(decrypted.to_vec())
    }
}

mod serde_base64_64 {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&BASE64.encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 64], D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let bytes = BASE64.decode(s).map_err(serde::de::Error::custom)?;
        let mut arr = [0u8; 64];
        if bytes.len() != 64 {
            return Err(serde::de::Error::custom("Invalid signature length"));
        }
        arr.copy_from_slice(&bytes);
        Ok(arr)
    }
}

mod serde_base64_32 {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&BASE64.encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 32], D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let bytes = BASE64.decode(s).map_err(serde::de::Error::custom)?;
        let mut arr = [0u8; 32];
        if bytes.len() != 32 {
            return Err(serde::de::Error::custom("Invalid public key length"));
        }
        arr.copy_from_slice(&bytes);
        Ok(arr)
    }
}
