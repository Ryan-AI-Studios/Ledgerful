//! Public ledger bundle export.
//!
//! Exports the engine's own signed ledger entries as a static, redaction-controlled,
//! cryptographically verifiable bundle suitable for publication on the web.
//!
//! The bundle is written to the caller-supplied output directory and contains:
//! - `manifest.json` — publisher identity, entry count, time range, signature metadata,
//!   and (when present) the signed chain head.
//! - `entries.ndjson` — one JSON object per line, allowlist-applied fields only.
//! - `index.html` — static, no-JS browse page.
//! - `verifier.html` — standalone offline WebCrypto verifier.
//! - `README.md` — explains the bundle, verification, allowlist, and honest ceiling.
//!
//! The manifest is signed by a dedicated bot keypair (`ledgerful-ledger-bot`),
//! separate from the engine's main signing key. Entry signatures are read-only and
//! are not modified by this export.

use crate::state::layout::get_layout;

use crate::ledger::db::LedgerDb;
use crate::ledger::federation::is_own_entry;
use crate::ledger::types::{ChainHead, LedgerEntry, VerificationStatus};
use crate::state::storage::StorageManager;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use hmac::{Hmac, KeyInit, Mac};
use ledgerful_ledger::crypto::read_or_create_export_key_file;
use miette::{IntoDiagnostic, Result, miette};
use owo_colors::{OwoColorize, Stream, Style};

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const PUBLISHER: &str = "ledgerful-ledger-bot";
const SIGNATURE_ALGORITHM: &str = "Ed25519";
/// Allowlist v2: adds non-sensitive `sig_version` so offline verifiers can
/// dual-path v1 full-sig verify vs v2 honesty fence (redacted provenance).
const ALLOWLIST_VERSION: u32 = 2;
const BOT_KEY_SEED_FILE: &str = "ledgerful-ledger-bot.key";
const BOT_KEY_PUB_FILE: &str = "ledgerful-ledger-bot.pub";
const PSEUDONYM_SECRET_FILE: &str = "pseudonym-secret.key";

/// Bot-specific errors surfaced to users.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
enum PublicExportError {
    #[error("failed to write {file}: {detail}")]
    WriteBundleFile { file: String, detail: String },
    #[error("failed to serialize {file}: {detail}")]
    Serialize { file: String, detail: String },
    #[error("bot key operation failed: {detail}")]
    BotKey { detail: String },
}

impl PublicExportError {
    fn write(file: impl Into<String>, detail: impl std::fmt::Display) -> Self {
        Self::WriteBundleFile {
            file: file.into(),
            detail: detail.to_string(),
        }
    }

    fn serialize(file: impl Into<String>, detail: impl std::fmt::Display) -> Self {
        Self::Serialize {
            file: file.into(),
            detail: detail.to_string(),
        }
    }
}

/// Manifest JSON payload.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    publisher: String,
    generated_at: String,
    entry_count: u64,
    time_range: Option<TimeRange>,
    signature_algorithm: String,
    signature: Option<String>,
    public_key: Option<String>,
    public_key_fingerprint: Option<String>,
    chain_head: Option<ChainHead>,
    allowlist_version: u32,
    honest_ceiling: String,
    entries_sha256: String,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct TimeRange {
    earliest: String,
    latest: String,
}

/// Public bundle export options.
pub struct ExportOptions<'a> {
    pub output: &'a Path,
    pub sign: bool,
    pub key: Option<&'a Path>,
    /// File with transaction ids of own entries that must not be published.
    pub leave_out: Option<&'a Path>,
}

/// Generate the public ledger bundle.
pub fn export_public_bundle(options: ExportOptions<'_>) -> Result<()> {
    let layout = get_layout()?;

    // Read-only access to ledger state. This export never writes ledger entries.
    let storage = StorageManager::open_read_only_sqlite_only(&layout)?;
    let db = LedgerDb::new(storage.get_connection());

    let mut entries = db
        .get_all_committed_ledger_entries()
        .map_err(|e| miette!("Failed to read ledger entries: {e}"))?;
    // Only this project's entries are published. Everything below (count, time
    // range, `generatedAt`, pages) is made from this list.
    let all_count = entries.len();
    entries.retain(is_own_entry);
    let left_out = all_count - entries.len();
    let withheld = match options.leave_out {
        Some(path) => withhold_entries(&mut entries, path)?,
        None => 0,
    };

    // Nothing is written before the entries and the leave-out file are accepted.
    let output = options.output;
    if !output.exists() {
        fs::create_dir_all(output)
            .map_err(|e| miette!("Failed to create output directory: {e}"))?;
    }
    let chain_head = db
        .get_chain_head()
        .map_err(|e| miette!("Failed to read chain head: {e}"))?;

    let keys_dir = options
        .key
        .map(PathBuf::from)
        .or_else(get_bot_keys_dir)
        .ok_or_else(|| miette!("Failed to determine keys directory"))?;
    // The pseudonym secret is always needed (pseudonyms are published in
    // entries.ndjson regardless of --sign), so we create/load it unconditionally.
    let pseudonym_secret = get_or_create_pseudonym_secret(&keys_dir)?;

    let public_entries: Vec<PublicEntry> = entries
        .iter()
        .map(|entry| PublicEntry::from_ledger_entry(entry, &pseudonym_secret))
        .collect::<Result<Vec<_>>>()?;

    let entries_ndjson = build_entries_ndjson(&public_entries)?;
    write_bundle_file(output, "entries.ndjson", &entries_ndjson)?;
    let entries_sha256 = sha256_hex(&entries_ndjson);

    let time_range = compute_time_range(&public_entries);

    let generated_at = entries
        .last()
        .map(|e| e.committed_at.clone())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string());

    let (_signature, _public_key, _public_key_fingerprint) = if options.sign {
        let (signing_key, verifying_key) = get_or_create_bot_keys_in(&keys_dir).map_err(|e| {
            miette!(
                "{}",
                PublicExportError::BotKey {
                    detail: e.to_string(),
                }
            )
        })?;

        let manifest_for_signing = Manifest {
            publisher: PUBLISHER.to_string(),
            generated_at: generated_at.clone(),
            entry_count: public_entries.len() as u64,
            time_range: time_range.clone(),
            signature_algorithm: SIGNATURE_ALGORITHM.to_string(),
            signature: None,
            public_key: None,
            public_key_fingerprint: None,
            chain_head: chain_head.clone(),
            allowlist_version: ALLOWLIST_VERSION,
            honest_ceiling: honest_ceiling_text(),
            entries_sha256: entries_sha256.clone(),
        };

        let manifest_json = serialize_manifest(&manifest_for_signing)?;
        let sig = signing_key.sign(&manifest_json);
        let pub_bytes = verifying_key.to_bytes();
        let fingerprint = sha256_fingerprint(&pub_bytes);

        let signature = Some(hex::encode(sig.to_bytes()));
        let public_key = Some(hex::encode(pub_bytes));
        let public_key_fingerprint = Some(format!("sha256:{fingerprint}"));

        write_bundle_file(output, "manifest.sig", sig.to_bytes().as_slice())?;
        write_bundle_file(output, "manifest.pub", pub_bytes.as_slice())?;

        let manifest = Manifest {
            signature: signature.clone(),
            public_key: public_key.clone(),
            public_key_fingerprint: public_key_fingerprint.clone(),
            ..manifest_for_signing
        };
        let manifest_json = serialize_manifest(&manifest)?;
        write_bundle_file(output, "manifest.json", &manifest_json)?;

        (signature, public_key, public_key_fingerprint)
    } else {
        let manifest = Manifest {
            publisher: PUBLISHER.to_string(),
            generated_at,
            entry_count: public_entries.len() as u64,
            time_range,
            signature_algorithm: SIGNATURE_ALGORITHM.to_string(),
            signature: None,
            public_key: None,
            public_key_fingerprint: None,
            chain_head,
            allowlist_version: ALLOWLIST_VERSION,
            honest_ceiling: honest_ceiling_text(),
            entries_sha256,
        };
        let manifest_json = serialize_manifest(&manifest)?;
        write_bundle_file(output, "manifest.json", &manifest_json)?;
        (None, None, None)
    };

    let index_html = build_index_html(&public_entries);
    write_bundle_file(output, "index.html", index_html.as_bytes())?;

    let verifier_html = build_verifier_html();
    write_bundle_file(output, "verifier.html", verifier_html.as_bytes())?;

    let readme = build_readme(options.sign, withheld);
    write_bundle_file(output, "README.md", readme.as_bytes())?;

    println!(
        "{} Public ledger bundle exported to {}",
        "SUCCESS:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold())),
        output.display()
    );
    println!(
        "  entries={}, signed={}",
        public_entries.len(),
        options.sign
    );
    if left_out > 0 {
        let noun = if left_out == 1 { "entry" } else { "entries" };
        println!("  left out {left_out} {noun} of linked projects");
    }
    if withheld > 0 {
        println!("  left {withheld} of this project's own entries out (--leave-out)");
    }

    Ok(())
}

/// Remove the entries that the `--leave-out` file names and return how many
/// were removed. An id that is no own entry is an error, so that a mistyped id
/// cannot publish the text it was meant to keep back.
fn withhold_entries(entries: &mut Vec<LedgerEntry>, path: &Path) -> Result<usize> {
    let text = fs::read_to_string(path).map_err(|e| {
        miette!(
            "Failed to read the --leave-out file {}: {e}",
            path.display()
        )
    })?;
    let ids = parse_leave_out_ids(&text);
    let known: BTreeSet<&str> = entries.iter().map(|e| e.tx_id.as_str()).collect();
    let unknown: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| !known.contains(id))
        .collect();
    if !unknown.is_empty() {
        return Err(miette!(
            "--leave-out names ids that are no own entry of this ledger: {}. Nothing was written.",
            unknown.join(", ")
        ));
    }
    let before = entries.len();
    entries.retain(|e| !ids.contains(e.tx_id.as_str()));
    Ok(before - entries.len())
}

/// One transaction id per line. Blank lines and `#` comments are skipped.
fn parse_leave_out_ids(text: &str) -> BTreeSet<&str> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

fn serialize_manifest(manifest: &Manifest) -> Result<Vec<u8>> {
    serde_json::to_vec(manifest)
        .map_err(|e| miette!("{}", PublicExportError::serialize("manifest.json", e)))
}

fn write_bundle_file(output: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let path = output.join(name);
    fs::write(&path, bytes).map_err(|e| miette!("{}", PublicExportError::write(name, e)))
}

fn compute_time_range(entries: &[PublicEntry]) -> Option<TimeRange> {
    if entries.is_empty() {
        return None;
    }
    let earliest = entries.first()?.committed_at.clone();
    let latest = entries.last()?.committed_at.clone();
    Some(TimeRange { earliest, latest })
}

fn sha256_fingerprint(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn get_bot_keys_dir() -> Option<PathBuf> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    Some(PathBuf::from(home).join(".ledgerful").join("keys"))
}

fn fresh_export_secret() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    use rand::Rng;
    rand::rng().fill_bytes(&mut bytes);
    bytes
}

fn get_or_create_bot_keys_in(keys_dir: &Path) -> Result<(SigningKey, VerifyingKey)> {
    fs::create_dir_all(keys_dir).into_diagnostic()?;
    let private_path = keys_dir.join(BOT_KEY_SEED_FILE);
    let public_path = keys_dir.join(BOT_KEY_PUB_FILE);

    // Preserve an existing published identity if its seed was removed.
    match public_path.symlink_metadata() {
        Ok(_) => match private_path.symlink_metadata() {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(miette!(
                    "The bot public key exists but its private seed is missing; restore the existing seed"
                ));
            }
            Err(error) => return Err(error).into_diagnostic(),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).into_diagnostic(),
    }

    let private = read_or_create_export_key_file(keys_dir, BOT_KEY_SEED_FILE, true, || {
        hex::encode(fresh_export_secret()).into_bytes()
    })?;
    let seed = decode_export_key(private, "private")?;
    let signing_key = SigningKey::from_bytes(&seed);
    let expected = signing_key.verifying_key();
    let public = read_or_create_export_key_file(keys_dir, BOT_KEY_PUB_FILE, false, || {
        hex::encode(expected.to_bytes()).into_bytes()
    })?;
    if decode_export_key(public, "public")? != expected.to_bytes() {
        return Err(miette!(
            "Bot keypair mismatch: public key does not match private seed"
        ));
    }
    Ok((signing_key, expected))
}

fn decode_export_key(bytes: Vec<u8>, kind: &str) -> Result<[u8; 32]> {
    let hex = String::from_utf8(bytes).map_err(|_| miette!("Invalid bot {kind} key encoding"))?;
    let decoded =
        hex::decode(hex.trim()).map_err(|_| miette!("Invalid bot {kind} key encoding"))?;
    decoded
        .try_into()
        .map_err(|_| miette!("Invalid bot {kind} key size"))
}

fn get_or_create_pseudonym_secret(keys_dir: &Path) -> Result<Vec<u8>> {
    fs::create_dir_all(keys_dir).into_diagnostic()?;
    let secret = read_or_create_export_key_file(keys_dir, PSEUDONYM_SECRET_FILE, true, || {
        fresh_export_secret().to_vec()
    })?;
    if secret.is_empty() {
        return Err(miette!("The public-export pseudonym secret is empty"));
    }
    Ok(secret)
}

/// One published entry in `entries.ndjson`.
///
/// Fields are limited to the allowlist and serialized in alphabetical order for
/// determinism.
#[derive(Debug, Serialize)]
struct PublicEntry {
    author_pseudonym: String,
    category: String,
    committed_at: String,
    entry_hash: String,
    public_key: Option<String>,
    reason: String,
    risk_level: Option<String>,
    /// Signature codec version (1 = legacy five-field; 2 = full provenance).
    /// Non-sensitive; required so offline verifiers dual-path honestly.
    sig_version: u32,
    signature: Option<String>,
    summary: String,
    tx_id: String,
    verification_result: Option<String>,
}

impl PublicEntry {
    fn from_ledger_entry(entry: &LedgerEntry, pseudonym_secret: &[u8]) -> Result<Self> {
        let author_pseudonym = compute_author_pseudonym(pseudonym_secret, &entry.author)?;
        let verification_result = entry.verification_status.map(|status| match status {
            VerificationStatus::Verified => "PASS".to_string(),
            VerificationStatus::PartiallyVerified => "PARTIAL".to_string(),
            VerificationStatus::Failed => "FAIL".to_string(),
            VerificationStatus::Unverified => "UNVERIFIED".to_string(),
        });

        let entry_hash = crate::ledger::crypto::compute_entry_hash_for_entry(entry)
            .map_err(|e| miette!("Failed to compute entry_hash for public export: {e}"))?;

        Ok(Self {
            author_pseudonym,
            category: entry.category.to_string(),
            committed_at: entry.committed_at.clone(),
            entry_hash,
            public_key: entry.public_key.clone(),
            reason: entry.reason.clone(),
            risk_level: entry.risk.clone(),
            sig_version: entry.sig_version,
            signature: entry.signature.clone(),
            summary: entry.summary.clone(),
            tx_id: entry.tx_id.clone(),
            verification_result,
        })
    }

    /// Serialize the public entry as an alphabetically-keyed JSON object.
    ///
    /// Using a `BTreeMap` guarantees stable key ordering, which keeps
    /// `entries.ndjson` byte-identical for the same ledger state.
    fn to_json_value(&self) -> BTreeMap<String, serde_json::Value> {
        let mut map = BTreeMap::new();
        map.insert(
            "author_pseudonym".to_string(),
            self.author_pseudonym.clone().into(),
        );
        map.insert("category".to_string(), self.category.clone().into());
        map.insert("committed_at".to_string(), self.committed_at.clone().into());
        map.insert("entry_hash".to_string(), self.entry_hash.clone().into());
        map.insert("public_key".to_string(), self.public_key.clone().into());
        map.insert("reason".to_string(), self.reason.clone().into());
        map.insert("risk_level".to_string(), self.risk_level.clone().into());
        map.insert(
            "sig_version".to_string(),
            serde_json::Value::from(self.sig_version),
        );
        map.insert("signature".to_string(), self.signature.clone().into());
        map.insert("summary".to_string(), self.summary.clone().into());
        map.insert("tx_id".to_string(), self.tx_id.clone().into());
        map.insert(
            "verification_result".to_string(),
            self.verification_result.clone().into(),
        );
        map
    }
}

pub fn compute_author_pseudonym(secret: &[u8], author: &str) -> Result<String> {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret).map_err(|_| miette!("invalid HMAC key length"))?;
    mac.update(author.as_bytes());
    let result = mac.finalize();
    Ok(hex::encode(result.into_bytes()))
}

fn build_entries_ndjson(entries: &[PublicEntry]) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    for entry in entries {
        let value = entry.to_json_value();
        let line = serde_json::to_vec(&value)
            .map_err(|e| miette!("{}", PublicExportError::serialize("entries.ndjson", e)))?;
        buf.extend_from_slice(&line);
        buf.push(b'\n');
    }
    Ok(buf)
}

fn honest_ceiling_text() -> String {
    "This bundle proves the manifest signature and the integrity of entries.ndjson. Legacy v1 entry signatures (sig_version=1) can be re-verified offline over the published five-field payload. v2 entry signatures (sig_version>=2) bind redacted provenance fields (entity, author, origin, …) that are not published — offline entry-sig re-verify is intentionally not claimed for v2; use `ledgerful verify --signatures` against the local ledger. Chain head (when present) is a rollback checkpoint, not a full offline chain walk (prev_hash is redacted). Key identity requires out-of-band fingerprint comparison.".to_string()
}

fn build_index_html(entries: &[PublicEntry]) -> String {
    let rows: String = entries
        .iter()
        .map(|entry| {
            format!(
                "<tr>\n<td>{tx_id}</td>\n<td>{category}</td>\n<td>{summary}</td>\n<td>{committed_at}</td>\n<td>{author}</td>\n<td>{risk}</td>\n</tr>\n",
                tx_id = html_escape(&entry.tx_id),
                category = html_escape(&entry.category),
                summary = html_escape(&entry.summary),
                committed_at = html_escape(&entry.committed_at),
                author = html_escape(&entry.author_pseudonym),
                risk = html_escape(entry.risk_level.as_deref().unwrap_or("—")),
            )
        })
        .collect();

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Public Ledger</title>
<style>
body {{ font-family: system-ui, -apple-system, sans-serif; margin: 2rem; }}
table {{ border-collapse: collapse; width: 100%; }}
th, td {{ border: 1px solid #ccc; padding: 0.5rem; text-align: left; }}
th {{ background: #f5f5f5; }}
tr:nth-child(even) {{ background: #fafafa; }}
</style>
</head>
<body>
<h1>Public Ledger</h1>
<p><a href="verifier.html">Offline verifier</a></p>
<table>
<thead>
<tr><th>tx_id</th><th>category</th><th>summary</th><th>committed_at</th><th>author_pseudonym</th><th>risk_level</th></tr>
</thead>
<tbody>
{rows}
</tbody>
</table>
</body>
</html>"#
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn build_verifier_html() -> String {
    r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Ledgerful Public Ledger Verifier</title>
<style>
body { font-family: system-ui, -apple-system, sans-serif; margin: 2rem; }
#status { font-weight: bold; }
.valid { color: green; }
.invalid { color: red; }
.unsigned { color: gray; }
.v2fence { color: #856404; }
pre { background: #f5f5f5; padding: 1rem; overflow-x: auto; }
table { border-collapse: collapse; width: 100%; }
th, td { border: 1px solid #ccc; padding: 0.5rem; text-align: left; }
.note { background: #fff8e1; border: 1px solid #ffe082; padding: 0.75rem 1rem; margin: 1rem 0; }
</style>
</head>
<body>
<h1>Ledgerful Public Ledger Verifier</h1>
<p>This page verifies the bundle's manifest signature and entry integrity using WebCrypto. It works offline; no external resources are loaded.</p>
<p><strong>Honesty fence:</strong> v1 entries (sig_version missing or 1) re-verify Ed25519 over the published five-field payload. v2 entries (sig_version ≥ 2) bind redacted provenance fields and are <em>not</em> re-verified offline here — use <code>ledgerful verify --signatures</code> on the local ledger.</p>
<p id="status">Loading bundle files...</p>
<div id="results"></div>
<script>
(async function() {
  const statusEl = document.getElementById('status');
  const resultsEl = document.getElementById('results');

  if (!window.crypto || !window.crypto.subtle) {
    statusEl.textContent = 'WebCrypto is unavailable in this browser. Use the CLI verifier instead.';
    return;
  }

  async function loadText(name) {
    const res = await fetch(name);
    if (!res.ok) throw new Error('Failed to load ' + name + ': ' + res.status);
    return res.text();
  }
  function hexToBytes(hex) {
    const bytes = new Uint8Array(hex.length / 2);
    for (let i = 0; i < hex.length; i += 2) {
      bytes[i / 2] = parseInt(hex.substr(i, 2), 16);
    }
    return bytes;
  }
  async function importEd25519PublicKey(rawBytes) {
    // Modern browsers support 'Ed25519'; Chromium historically used 'NODE-ED25519'.
    for (const alg of ['Ed25519', 'NODE-ED25519']) {
      try {
        return await window.crypto.subtle.importKey(
          'raw',
          rawBytes,
          { name: alg, namedCurve: alg },
          false,
          ['verify']
        );
      } catch (e) {
        // Try the next algorithm name.
      }
    }
    throw new Error('Ed25519 is not supported by this browser');
  }
  async function verifyEd25519(keyBytes, sigBytes, payloadBytes) {
    const key = await importEd25519PublicKey(keyBytes);
    return await window.crypto.subtle.verify(key.algorithm.name, key, sigBytes, payloadBytes);
  }
  async function sha256Hex(data) {
    const digest = await window.crypto.subtle.digest('SHA-256', data);
    return Array.from(new Uint8Array(digest)).map(b => b.toString(16).padStart(2, '0')).join('');
  }
  // DOM-safe helpers: free-text fields always go through textContent, never innerHTML.
  function appendCell(tr, v) {
    const td = document.createElement('td');
    td.textContent = v == null ? '' : String(v);
    tr.appendChild(td);
  }
  function appendStatusCell(tr, label, cls) {
    const td = document.createElement('td');
    td.textContent = label;
    td.className = cls;
    tr.appendChild(td);
  }
  function appendText(parent, text) {
    parent.appendChild(document.createTextNode(text));
  }
  function appendStatusLabel(parent, label, cls) {
    const span = document.createElement('span');
    span.textContent = label;
    span.className = cls;
    parent.appendChild(span);
  }

  try {
    const manifestText = await loadText('manifest.json');
    const manifest = JSON.parse(manifestText);
    const sigHex = manifest.signature;
    const pubHex = manifest.publicKey;

    let manifestValid = false;
    if (sigHex && pubHex) {
      const sigBytes = hexToBytes(sigHex);
      const pubBytes = hexToBytes(pubHex);
      // The signature covers the manifest with signature fields null.
      const canonical = JSON.parse(JSON.stringify(manifest));
      canonical.signature = null;
      canonical.publicKey = null;
      canonical.publicKeyFingerprint = null;
      const canonicalText = JSON.stringify(canonical);
      manifestValid = await verifyEd25519(pubBytes, sigBytes, new TextEncoder().encode(canonicalText));
    }

    const manifestStatus = document.createElement('p');
    const manifestStrong = document.createElement('strong');
    manifestStrong.textContent = 'Manifest:';
    manifestStatus.appendChild(manifestStrong);
    appendText(manifestStatus, ' ');
    if (manifestValid) {
      appendStatusLabel(manifestStatus, 'VALID', 'valid');
    } else if (sigHex) {
      appendStatusLabel(manifestStatus, 'INVALID', 'invalid');
    } else {
      appendStatusLabel(manifestStatus, 'UNSIGNED', 'unsigned');
    }
    resultsEl.appendChild(manifestStatus);

    if (manifest.chainHead) {
      const chainP = document.createElement('p');
      const chainStrong = document.createElement('strong');
      chainStrong.textContent = 'Chain head:';
      chainP.appendChild(chainStrong);
      appendText(chainP, ' present (length=');
      appendText(chainP, String(manifest.chainHead.length != null ? manifest.chainHead.length : '?'));
      appendText(chainP, '). Full prev_hash walk is not re-verified offline (prev_hash redacted).');
      resultsEl.appendChild(chainP);
    }

    const entriesText = await loadText('entries.ndjson');
    const expectedEntriesHash = manifest.entriesSha256;
    const actualEntriesHash = await sha256Hex(new TextEncoder().encode(entriesText));
    const entriesHashMatch = expectedEntriesHash && expectedEntriesHash === actualEntriesHash;
    const entriesStatus = document.createElement('p');
    const entriesStrong = document.createElement('strong');
    entriesStrong.textContent = 'Entries:';
    entriesStatus.appendChild(entriesStrong);
    appendText(entriesStatus, ' ');
    if (entriesHashMatch) {
      appendStatusLabel(entriesStatus, 'MATCH', 'valid');
      appendText(entriesStatus, ' (');
      appendText(entriesStatus, actualEntriesHash);
      appendText(entriesStatus, ')');
    } else if (expectedEntriesHash) {
      appendStatusLabel(entriesStatus, 'MISMATCH', 'invalid');
      appendText(entriesStatus, ' (expected ');
      appendText(entriesStatus, expectedEntriesHash);
      appendText(entriesStatus, ', got ');
      appendText(entriesStatus, actualEntriesHash);
      appendText(entriesStatus, ')');
    } else {
      appendStatusLabel(entriesStatus, 'NO HASH', 'unsigned');
    }
    resultsEl.appendChild(entriesStatus);

    const note = document.createElement('div');
    note.className = 'note';
    note.textContent = 'SIGNATURE: v2 rows are not re-verified offline (v2 provenance fields redacted; verify with local ledgerful verify --signatures). v1 rows use the legacy five-field basis.';
    resultsEl.appendChild(note);

    const lines = entriesText.split('\n').filter(line => line.trim());

    const table = document.createElement('table');
    const thead = document.createElement('thead');
    const headRow = document.createElement('tr');
    for (const h of ['tx_id', 'category', 'summary', 'sig_version', 'status']) {
      const th = document.createElement('th');
      th.textContent = h;
      headRow.appendChild(th);
    }
    thead.appendChild(headRow);
    table.appendChild(thead);
    const tbody = document.createElement('tbody');

    for (const line of lines) {
      const entry = JSON.parse(line);
      const key = entry.public_key ? hexToBytes(entry.public_key) : null;
      const sig = entry.signature ? hexToBytes(entry.signature) : null;
      // Dual-path by sig_version (default 1 when missing = historical bundles).
      const sigVersion = (entry.sig_version == null) ? 1 : Number(entry.sig_version);
      let label = 'UNSIGNED';
      let cls = 'unsigned';
      if (key && sig) {
        if (sigVersion >= 2) {
          // Honesty fence: full v2 payload fields are redacted from the public
          // allowlist; do not claim crypto verify of the free-text provenance.
          label = 'SIGNATURE: not re-verified offline (v2 provenance fields redacted; verify with local ledgerful verify --signatures)';
          cls = 'v2fence';
        } else {
          // VERIFY-ON-RAW: legacy five-field basis uses raw published fields.
          // Display uses textContent only — never merge escaping into this basis.
          const basis = `tx_id:${entry.tx_id}\ncategory:${entry.category}\nsummary:${entry.summary}\nreason:${entry.reason}\ncommitted_at:${entry.committed_at}`;
          const payload = new TextEncoder().encode(basis);
          try {
            const entryValid = await verifyEd25519(key, sig, payload);
            label = entryValid ? 'VALID' : 'INVALID';
            cls = entryValid ? 'valid' : 'invalid';
          } catch (e) {
            label = 'INVALID';
            cls = 'invalid';
          }
        }
      }
      const tr = document.createElement('tr');
      appendCell(tr, entry.tx_id);
      appendCell(tr, entry.category);
      appendCell(tr, entry.summary || '');
      appendCell(tr, String(sigVersion));
      appendStatusCell(tr, label, cls);
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    resultsEl.appendChild(table);

    statusEl.textContent = 'Verification complete.';
  } catch (err) {
    statusEl.textContent = 'Verification failed: ' + err.message;
    statusEl.className = 'invalid';
  }
})();
</script>
</body>
</html>"#
    .to_string()
}

fn build_readme(signed: bool, withheld: usize) -> String {
    let withheld_note = if withheld > 0 {
        format!("\nThe publisher left {withheld} of this project's own entries out of this bundle.")
    } else {
        String::new()
    };
    format!(
        r#"# Ledgerful Public Ledger Bundle

This bundle is a redacted, cryptographically verifiable export of the Ledgerful
engine's own signed ledger entries.
Entries copied from linked projects are never in this bundle.{withheld_note}

## Files

- `manifest.json` — publisher identity, entry count, time range, signature
  metadata, an SHA-256 hash of `entries.ndjson`, and (if present) the signed
  chain head.
- `entries.ndjson` — one JSON object per line containing only the allowlisted
  fields.
- `index.html` — static browse page (no JavaScript).
- `verifier.html` — standalone offline WebCrypto verifier. Open this file in a
  modern browser to verify the manifest signature, entries.ndjson integrity,
  and (for v1 rows only) entry Ed25519 signatures. v2 entry signatures require
  unredacted provenance fields and are verified with the local CLI.
- `README.md` — this file.

## Allowlist

Each published entry includes only:

- `tx_id`
- `category`
- `summary`
- `reason`
- `committed_at`
- `author_pseudonym` (HMAC-SHA256 keyed hash of the author)
- `verification_result`
- `risk_level`
- `entry_hash`
- `sig_version` (1 = legacy five-field; 2 = full provenance)
- `signature`
- `public_key`

The following are intentionally redacted: internal IDs, entry type, entity
path, normalized entity, change type, breaking flag, outcome notes, origin,
trace ID, related tickets, raw author, observed flag, and previous chain hash.

## Verification

1. Open `verifier.html` in a browser (manifest + entries hash always; v1 entry
   sigs offline; v2 entry sigs honesty-fenced), or
2. Full entry + chain verify against the source ledger:
   `ledgerful verify --signatures --chain`
3. Export: `ledgerful ledger export-public --output <dir> --sign`

If signed, the bundle also contains:

- `manifest.sig` — raw Ed25519 signature over `manifest.json`
- `manifest.pub` — raw Ed25519 verifying key

## Honest ceiling

{ceiling}

## Bot key

The manifest is signed by a dedicated `ledgerful-ledger-bot` keypair that is
separate from the engine's main signing key. This keeps bundle-key rotation
independent of the engine's signing identity.

## Signed

{signed}
"#,
        ceiling = honest_ceiling_text(),
        signed = if signed {
            "Yes — `manifest.sig` and `manifest.pub` are present."
        } else {
            "No — this bundle was exported without `--sign`."
        }
    )
}

/// Verify a public bundle's manifest signature using the provided bot public key.
///
/// The signature is computed over the manifest JSON with `signature`,
/// `publicKey`, and `publicKeyFingerprint` set to null, so this helper
/// reconstructs that canonical form before verifying.
pub fn verify_manifest_signature(
    manifest_json: &[u8],
    signature_hex: &str,
    public_key_hex: &str,
) -> bool {
    let canonical_json = match canonical_manifest_for_verify(manifest_json) {
        Some(j) => j,
        None => return false,
    };

    let Ok(pub_bytes) = hex::decode(public_key_hex) else {
        return false;
    };
    let Ok(pub_array) = pub_bytes.try_into() else {
        return false;
    };
    let Ok(verifying_key) = VerifyingKey::from_bytes(&pub_array) else {
        return false;
    };
    let Ok(sig_bytes) = hex::decode(signature_hex) else {
        return false;
    };
    let Ok(sig_array) = sig_bytes.try_into() else {
        return false;
    };
    let signature = ed25519_dalek::Signature::from_bytes(&sig_array);
    verifying_key
        .verify_strict(&canonical_json, &signature)
        .is_ok()
}

/// Strip the mutable signature fields from a published manifest so it matches
/// the bytes that were actually signed.
fn canonical_manifest_for_verify(manifest_json: &[u8]) -> Option<Vec<u8>> {
    let mut manifest: serde_json::Value = serde_json::from_slice(manifest_json).ok()?;
    if let Some(obj) = manifest.as_object_mut() {
        obj.insert("signature".to_string(), serde_json::Value::Null);
        obj.insert("publicKey".to_string(), serde_json::Value::Null);
        obj.insert("publicKeyFingerprint".to_string(), serde_json::Value::Null);
    }
    serde_json::to_vec(&manifest).ok()
}

/// Compute an author pseudonym deterministically from a secret and author string.
#[cfg(test)]
pub fn test_compute_author_pseudonym(secret: &[u8], author: &str) -> String {
    compute_author_pseudonym(secret, author).expect("test secret is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leave_out_ids_skip_comments_blank_lines_bom_and_repeats() {
        let ids = parse_leave_out_ids("\u{feff}# why\r\n\r\n  tx-a  \r\ntx-b\r\ntx-a\r\n");
        assert_eq!(ids.into_iter().collect::<Vec<_>>(), ["tx-a", "tx-b"]);
    }

    #[test]
    fn concurrent_export_initialization_preserves_one_identity() {
        let temp = tempfile::tempdir().unwrap();
        let keys = temp.path();
        let barrier = std::sync::Barrier::new(4);
        let identities = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        let (_, public) = get_or_create_bot_keys_in(keys).unwrap();
                        let pseudonym = get_or_create_pseudonym_secret(keys).unwrap();
                        (public.to_bytes(), pseudonym)
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(identities.windows(2).all(|pair| pair[0] == pair[1]));
        assert_eq!(fs::read_dir(keys).unwrap().count(), 3);
    }

    #[test]
    fn export_bot_reuses_legacy_seed_and_refuses_mismatched_public_key() {
        let temp = tempfile::tempdir().unwrap();
        let keys = temp.path();
        let seed_path = keys.join(BOT_KEY_SEED_FILE);
        let public_path = keys.join(BOT_KEY_PUB_FILE);
        let legacy_seed = SigningKey::from_bytes(&[7; 32]);
        fs::write(
            &seed_path,
            format!("{}\n", hex::encode(legacy_seed.to_bytes())),
        )
        .unwrap();
        let (_, public) = get_or_create_bot_keys_in(keys).unwrap();
        assert_eq!(public.to_bytes(), legacy_seed.verifying_key().to_bytes());

        let mismatch = hex::encode(SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes());
        fs::write(&public_path, &mismatch).unwrap();
        assert!(
            get_or_create_bot_keys_in(keys)
                .unwrap_err()
                .to_string()
                .contains("Bot keypair mismatch")
        );
        assert_eq!(fs::read_to_string(public_path).unwrap(), mismatch);
    }

    #[test]
    fn export_bot_refuses_to_change_an_orphaned_public_identity() {
        let temp = tempfile::tempdir().unwrap();
        let keys = temp.path();
        let public = hex::encode(SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes());
        let public_path = keys.join(BOT_KEY_PUB_FILE);
        fs::write(&public_path, &public).unwrap();
        assert!(get_or_create_bot_keys_in(keys).is_err());
        assert!(!keys.join(BOT_KEY_SEED_FILE).exists());
        assert_eq!(fs::read_to_string(public_path).unwrap(), public);
    }

    #[test]
    fn an_occupied_secret_slot_is_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let occupied = temp.path().join(PSEUDONYM_SECRET_FILE);
        fs::create_dir(&occupied).unwrap();
        assert!(get_or_create_pseudonym_secret(temp.path()).is_err());
        assert!(occupied.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn fresh_export_secrets_have_a_protected_current_user_dacl() {
        let temp = tempfile::tempdir().unwrap();
        get_or_create_bot_keys_in(temp.path()).unwrap();
        get_or_create_pseudonym_secret(temp.path()).unwrap();
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        for name in [BOT_KEY_SEED_FILE, PSEUDONYM_SECRET_FILE] {
            let output = std::process::Command::new(&powershell)
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(
                    r#"$ErrorActionPreference = 'Stop'
$sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
$acl = Get-Acl -LiteralPath $env:LEDGERFUL_TEST_EXPORT_KEY_PATH
$rules = @($acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier]))
if (!$acl.AreAccessRulesProtected -or $rules.Count -ne 1 -or $rules[0].IdentityReference -ne $sid) {
    exit 1
}"#,
                )
                .env("LEDGERFUL_TEST_EXPORT_KEY_PATH", temp.path().join(name))
                .output()
                .unwrap();
            assert!(output.status.success(), "{name} DACL was not restricted");
        }
    }

    #[cfg(unix)]
    #[test]
    fn export_secret_files_are_private_and_links_are_refused() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = tempfile::tempdir().unwrap();
        let keys = temp.path();
        get_or_create_bot_keys_in(keys).unwrap();
        get_or_create_pseudonym_secret(keys).unwrap();
        for name in [BOT_KEY_SEED_FILE, PSEUDONYM_SECRET_FILE] {
            let path = keys.join(name);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::remove_file(&path).unwrap();
            let target = keys.join("absent");
            symlink(&target, &path).unwrap();
            assert!(read_or_create_export_key_file(keys, name, true, Vec::new).is_err());
            assert!(!target.exists());
            assert!(path.symlink_metadata().unwrap().is_symlink());
        }
    }

    #[test]
    fn public_entry_to_json_sorted_keys() {
        let entry = PublicEntry {
            author_pseudonym: "p".to_string(),
            category: "FEATURE".to_string(),
            committed_at: "2026-07-14T12:00:00Z".to_string(),
            entry_hash: "h".to_string(),
            public_key: None,
            reason: "r".to_string(),
            risk_level: None,
            sig_version: 2,
            signature: None,
            summary: "s".to_string(),
            tx_id: "tx".to_string(),
            verification_result: None,
        };
        let value = entry.to_json_value();
        let keys: Vec<&String> = value.keys().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }

    #[test]
    fn html_escape_escapes_special_chars() {
        assert_eq!(
            html_escape("<script>alert(1)</script>"),
            "&lt;script&gt;alert(1)&lt;/script&gt;"
        );
        assert_eq!(html_escape("\"quoted\""), "&quot;quoted&quot;");
        assert_eq!(html_escape("a & b"), "a &amp; b");
    }

    #[test]
    fn compute_author_pseudonym_deterministic() {
        let secret = b"secret-key-32-bytes-long0000000";
        let a = compute_author_pseudonym(secret, "alice@example.com").unwrap();
        let b = compute_author_pseudonym(secret, "alice@example.com").unwrap();
        assert_eq!(a, b);
        let c = compute_author_pseudonym(secret, "bob@example.com").unwrap();
        assert_ne!(a, c);
    }

    fn sample_malicious_entry() -> PublicEntry {
        PublicEntry {
            author_pseudonym: "p".to_string(),
            category: "<img onerror=x>".to_string(),
            committed_at: "2026-07-14T12:00:00Z".to_string(),
            entry_hash: "h".to_string(),
            public_key: None,
            reason: "r".to_string(),
            risk_level: None,
            sig_version: 2,
            signature: None,
            summary: "<script>alert(1)</script>".to_string(),
            tx_id: "tx".to_string(),
            verification_result: None,
        }
    }

    /// index.html must HTML-escape free-text fields (good-path micro-regression).
    #[test]
    fn build_index_html_escapes_malicious_summary_and_category() {
        let html = build_index_html(&[sample_malicious_entry()]);
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "summary must be HTML-escaped"
        );
        assert!(
            html.contains("&lt;img onerror=x&gt;"),
            "category must be HTML-escaped"
        );
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "raw script tag must not appear unescaped"
        );
        assert!(
            !html.contains("<img onerror=x>"),
            "raw img tag must not appear unescaped"
        );
    }

    /// Emitted verifier.html must use DOM-safe row/status rendering (0075 XSS hotfix).
    #[test]
    fn build_verifier_html_uses_dom_safe_patterns() {
        let html = build_verifier_html();

        assert!(
            html.contains("function appendCell(tr, v)"),
            "verifier must define appendCell helper"
        );
        assert!(
            html.contains("function appendStatusCell(tr, label, cls)"),
            "verifier must define appendStatusCell helper"
        );
        assert!(
            html.contains("td.textContent"),
            "verifier must assign cell text via textContent"
        );
        assert!(
            html.contains("appendCell(tr, entry.tx_id)"),
            "tx_id must be rendered via appendCell"
        );
        assert!(
            html.contains("appendCell(tr, entry.category)"),
            "category must be rendered via appendCell"
        );
        assert!(
            html.contains("appendCell(tr, entry.summary || '')"),
            "summary must be rendered via appendCell"
        );
        assert!(
            html.contains("appendStatusCell(tr, label, cls)"),
            "status label must be rendered via appendStatusCell"
        );
        assert!(
            html.contains("VERIFY-ON-RAW"),
            "verifier must pin VERIFY-ON-RAW comment so basis stays on raw fields"
        );
        assert!(
            html.contains(
                "const basis = `tx_id:${entry.tx_id}\\ncategory:${entry.category}\\nsummary:${entry.summary}\\nreason:${entry.reason}\\ncommitted_at:${entry.committed_at}`"
            ),
            "signature basis must still use raw entry fields"
        );

        // Row sink must not return: no tr.innerHTML of entry free-text.
        assert!(
            !html.contains("tr.innerHTML"),
            "tr.innerHTML must not appear in verifier template"
        );
        for field in [
            "entry.tx_id",
            "entry.category",
            "entry.summary",
            "entry.reason",
        ] {
            let needle_patterns = [
                format!("innerHTML = '<td>' + {field}"),
                format!("innerHTML = \"<td>\" + {field}"),
                format!("innerHTML += {field}"),
                format!("innerHTML = {field}"),
            ];
            for needle in &needle_patterns {
                assert!(
                    !html.contains(needle.as_str()),
                    "must not concatenate {field} into innerHTML (found {needle})"
                );
            }
        }

        // Status lines must not interpolate hashes into innerHTML.
        assert!(
            !html.contains("actualEntriesHash")
                || !html
                    .lines()
                    .any(|line| line.contains("innerHTML") && line.contains("actualEntriesHash")),
            "actualEntriesHash must not be interpolated into an innerHTML assignment"
        );
        assert!(
            !html.contains("expectedEntriesHash")
                || !html.lines().any(|line| {
                    line.contains("innerHTML") && line.contains("expectedEntriesHash")
                }),
            "expectedEntriesHash must not be interpolated into an innerHTML assignment"
        );
        assert!(
            html.contains("appendText(entriesStatus, actualEntriesHash)")
                || html.contains("appendText(entriesStatus, expectedEntriesHash)"),
            "hash values must be appended as text nodes"
        );
    }

    /// Source-level structural guard: no innerHTML concatenation with entry free-text fields.
    #[test]
    fn public_export_source_has_no_innerhtml_entry_field_sink() {
        let source = include_str!("public_export.rs");
        // Look only at the verifier template body for the classic sink patterns.
        let re_row = regex::Regex::new(r"tr\.innerHTML\s*=").expect("valid regex");
        let re_entry =
            regex::Regex::new(r"innerHTML\s*[+]?=\s*.*entry\.(summary|tx_id|category|reason)")
                .expect("valid regex");
        assert!(
            !re_row.is_match(source),
            "source must not assign tr.innerHTML"
        );
        assert!(
            !re_entry.is_match(source),
            "source must not concatenate entry free-text fields into innerHTML"
        );
    }
}
