use crate::types::{Category, ChangeType, EntryType, LedgerEntry};
use ed25519_dalek::{Signature, SignatureError, Signer, SigningKey, Verifier, VerifyingKey};

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// Legacy five-field Ed25519 payload (historical rows only).
pub const LEDGER_SIG_VERSION_V1: u32 = 1;
/// Full provenance Ed25519 payload (new commits).
pub const LEDGER_SIG_VERSION_V2: u32 = 2;
/// Production sign version for new commits.
pub const CURRENT_LEDGER_SIG_VERSION: u32 = LEDGER_SIG_VERSION_V2;

/// Classification of a signature relative to the trusted-key pin list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureTrustStatus {
    /// Crypto-valid and public key is in `intent.trusted_public_keys`.
    ValidTrusted,
    /// Crypto-valid but public key is not pinned (or pin list empty).
    ValidUnknownKey,
    /// Signature does not verify, version rejected, or consistency failure.
    Invalid,
    /// No signature present.
    Unsigned,
}

impl SignatureTrustStatus {
    /// Frozen CLI / dashboard vocabulary (0072 / 0074 / 0076).
    pub fn as_str(self) -> &'static str {
        match self {
            SignatureTrustStatus::ValidTrusted => "VALID (trusted)",
            SignatureTrustStatus::ValidUnknownKey => "VALID (unknown key)",
            SignatureTrustStatus::Invalid => "INVALID",
            SignatureTrustStatus::Unsigned => "UNSIGNED",
        }
    }

    pub fn is_crypto_valid(self) -> bool {
        matches!(
            self,
            SignatureTrustStatus::ValidTrusted | SignatureTrustStatus::ValidUnknownKey
        )
    }
}

/// Validation failure for `intent.trusted_public_keys` entries.
///
/// Display strings are locked: `config/validate.rs` embeds `{reason}`.
#[derive(Debug, thiserror::Error)]
pub enum TrustedKeyError {
    #[error("trusted public key is empty")]
    Empty,
    #[error("trusted public key must be hex, not PEM")]
    Pem,
    #[error("trusted public key must be 64 hex chars, got {0}")]
    Length(usize),
    #[error("trusted public key contains non-hex characters")]
    NonHex,
}

/// Key I/O and signing failures. `Diagnostic` so `?` into `miette::Result` still works.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
pub enum CryptoError {
    #[error("Failed to locate home directory")]
    HomeDirectory(#[source] std::env::VarError),
    #[error("Invalid private key size")]
    InvalidPrivateKeySize(#[source] std::array::TryFromSliceError),
    #[error("Invalid public key size")]
    InvalidPublicKeySize(#[source] std::array::TryFromSliceError),
    #[error(
        "Keypair consistency check failed: public key does not match private seed. Refusing to sign."
    )]
    KeypairMismatch,
    #[error(
        "Keypair consistency check failed: public key does not match private seed. Refusing to sign chain head."
    )]
    KeypairMismatchChainHead,
    #[error("Refusing to write key file {path:?} outside state root {root:?}")]
    PathEscape { path: PathBuf, root: PathBuf },
    #[error(
        "Refusing to create key file {path:?}: the path is occupied by something other than a regular file"
    )]
    KeyPathOccupied { path: PathBuf },
    #[error(
        "Refusing to create key file {path:?}: it cannot be published atomically on this file system ({source}); file systems without hard links (FAT/exFAT, some network shares) cannot hold the Ledgerful keys directory"
    )]
    AtomicPublishUnavailable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Utf8(#[from] std::string::FromUtf8Error),
    #[error("{0}")]
    Hex(#[from] hex::FromHexError),
    #[error("Failed to encode v2 signing payload: {0}")]
    Encode(#[source] SignatureVerifyError),
    #[error(transparent)]
    InvalidVerifyingKey(SignatureError),
}

/// All fields required to encode/sign/verify a v2 (or v1) ledger entry payload.
#[derive(Debug, Clone)]
pub struct LedgerSignInput {
    pub sig_version: u32,
    pub tx_id: String,
    pub category: String,
    pub summary: String,
    pub reason: String,
    pub committed_at: String,
    pub entity: String,
    pub change_type: String,
    pub entry_type: String,
    pub author: String,
    pub risk: String,
    pub is_breaking: bool,
    pub related_tickets: String,
    pub origin: String,
    /// Not signed; used for derive-at-verify consistency (v2 only).
    pub entity_normalized: String,
}

impl LedgerSignInput {
    /// The signed fields of a stored entry. A `PEER` row came by team sync and
    /// was `LOCAL` where it was signed, so its payload says `LOCAL`.
    pub fn from_entry(entry: &LedgerEntry) -> Self {
        let signed_origin = if entry.origin == "PEER" {
            "LOCAL"
        } else {
            entry.origin.as_str()
        };
        Self {
            sig_version: entry.sig_version,
            tx_id: entry.tx_id.clone(),
            category: entry.category.to_string(),
            summary: entry.summary.clone(),
            reason: entry.reason.clone(),
            committed_at: entry.committed_at.clone(),
            entity: entry.entity.clone(),
            change_type: entry.change_type.to_string(),
            entry_type: entry.entry_type.to_string(),
            author: entry.author.clone(),
            risk: entry.risk.clone().unwrap_or_default(),
            is_breaking: entry.is_breaking,
            related_tickets: entry.related_tickets.clone().unwrap_or_default(),
            origin: signed_origin.to_string(),
            entity_normalized: entry.entity_normalized.clone(),
        }
    }

    /// Build a v2 input for a new production commit.
    #[allow(clippy::too_many_arguments)]
    pub fn for_new_commit(
        tx_id: &str,
        category: Category,
        summary: &str,
        reason: &str,
        committed_at: &str,
        entity: &str,
        entity_normalized: &str,
        change_type: ChangeType,
        entry_type: EntryType,
        author: &str,
        risk: Option<&str>,
        is_breaking: bool,
        related_tickets: Option<&str>,
        origin: &str,
    ) -> Self {
        Self {
            sig_version: CURRENT_LEDGER_SIG_VERSION,
            tx_id: tx_id.to_string(),
            category: category.to_string(),
            summary: summary.to_string(),
            reason: reason.to_string(),
            committed_at: committed_at.to_string(),
            entity: entity.to_string(),
            change_type: change_type.to_string(),
            entry_type: entry_type.to_string(),
            author: author.to_string(),
            risk: risk.unwrap_or("").to_string(),
            is_breaking,
            related_tickets: related_tickets.unwrap_or("").to_string(),
            origin: origin.to_string(),
            entity_normalized: entity_normalized.to_string(),
        }
    }
}

/// Resolve `~/.ledgerful/keys` **without** creating the directory.
///
/// Prefer this for read-only probes (doctor pin remediation). Callers that
/// need a writable key store should use [`get_keys_dir`].
pub fn keys_dir_path() -> Result<PathBuf, CryptoError> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .map_err(CryptoError::HomeDirectory)?;
    Ok(home.join(".ledgerful").join("keys"))
}

/// Resolve and ensure `~/.ledgerful/keys` exists (creates when missing).
pub fn get_keys_dir() -> Result<PathBuf, CryptoError> {
    let keys_dir = keys_dir_path()?;
    if !keys_dir.exists() {
        fs::create_dir_all(&keys_dir)?;
    }
    Ok(keys_dir)
}

pub fn get_or_create_keys() -> Result<(SigningKey, VerifyingKey), CryptoError> {
    let keys_dir = get_keys_dir()?;
    get_or_create_keys_in(&keys_dir)
}

pub fn get_or_create_keys_in(keys_dir: &Path) -> Result<(SigningKey, VerifyingKey), CryptoError> {
    if !keys_dir.exists() {
        fs::create_dir_all(keys_dir)?;
    }

    let priv_path = keys_dir.join("private.key");
    let legacy_priv_path = keys_dir.join("private.pem");
    let pub_path = keys_dir.join("public.pem");

    // Active one-time migration: rename the misnamed legacy private key file
    // to the canonical name. We only rename when the target does not already
    // exist, so an existing `private.key` is never clobbered. If the rename
    // fails, we fall back to reading from the legacy path for this call so
    // the user's existing key is never lost. On success, apply the same
    // user-only permissions as a fresh write (0238).
    if legacy_priv_path.exists() && !priv_path.exists() {
        match fs::rename(&legacy_priv_path, &priv_path) {
            Ok(()) => {
                assert_within_state_root(&priv_path, keys_dir)?;
                restrict_private_key_permissions(&priv_path)?;
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to rename legacy private key {:?} to {:?}: {e}. Reading from legacy path.",
                    legacy_priv_path,
                    priv_path
                );
            }
        }
    }

    // Resolve which private-key file to use. Prefer the canonical
    // `private.key`; fall back to the legacy `private.pem` only if the
    // rename failed (i.e. `private.key` still doesn't exist but the
    // legacy file does).
    let priv_file: Option<&Path> = if priv_path.exists() {
        Some(&priv_path)
    } else if legacy_priv_path.exists() {
        Some(&legacy_priv_path)
    } else {
        None
    };

    if let Some(priv_file) = priv_file {
        let signing_key = read_private_key(priv_file)?;

        // If the public key file is missing, derive it from the private
        // seed rather than minting a brand-new identity. This preserves
        // the user's existing signing identity even if `public.pem` was
        // lost or never written. A stored public key that disagrees with
        // the seed is rewritten: the private seed is authoritative.
        let verifying_key = ensure_public_key(keys_dir, &pub_path, &signing_key)?;

        Ok((signing_key, verifying_key))
    } else {
        // No private key exists at all — fresh install.
        create_fresh_keypair(keys_dir)
    }
}

/// Bound on the publish/verify loop in [`ensure_public_key`]. Each pass either returns
/// or reacts to another writer, so a few passes cover any interleaving of honest runs.
const PUBLIC_KEY_ATTEMPTS: u32 = 4;

/// Fresh install: generate a keypair and publish `private.key` without replacing
/// anything. If another run published one first, adopt that key so both runs sign with
/// one identity, then make sure `public.pem` matches the key actually in use.
fn create_fresh_keypair(keys_dir: &Path) -> Result<(SigningKey, VerifyingKey), CryptoError> {
    let priv_path = keys_dir.join("private.key");
    let pub_path = keys_dir.join("public.pem");

    let mut bytes = [0u8; 32];
    use rand::Rng;
    rand::rng().fill_bytes(&mut bytes);
    let fresh_key = SigningKey::from_bytes(&bytes);
    let priv_hex = hex::encode(fresh_key.to_bytes());

    assert_within_state_root(&priv_path, keys_dir)?;
    let signing_key = match write_new_key_file(&priv_path, priv_hex.as_bytes(), true) {
        Ok(()) => {
            restrict_private_key_permissions(&priv_path)?;
            fresh_key
        }
        Err(e) if is_already_exists(&e) => {
            // Another run published first. Its file appeared complete (publication is a
            // single link of a fully written file), so it is read once, not polled.
            require_regular_file(&priv_path)?;
            read_private_key(&priv_path)?
        }
        Err(e) => return Err(e),
    };
    let verifying_key = ensure_public_key(keys_dir, &pub_path, &signing_key)?;
    Ok((signing_key, verifying_key))
}

/// Make `public.pem` hold the public key of `signing_key` and return that key.
///
/// A missing file is published without replacing anything; a file another writer
/// published meanwhile is read and verified, never accepted unread. A regular file (or a
/// link resolving to one) that holds a different key is replaced atomically: the link
/// itself is replaced, its target is never written. A dangling link, directory or other
/// non-file is refused.
fn ensure_public_key(
    keys_dir: &Path,
    pub_path: &Path,
    signing_key: &SigningKey,
) -> Result<VerifyingKey, CryptoError> {
    let derived = signing_key.verifying_key();
    let derived_hex = hex::encode(derived.to_bytes());
    let mut last_error: Option<std::io::Error> = None;
    for _ in 0..PUBLIC_KEY_ATTEMPTS {
        let meta = match fs::symlink_metadata(pub_path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                assert_within_state_root(pub_path, keys_dir)?;
                match write_new_key_file(pub_path, derived_hex.as_bytes(), false) {
                    Ok(()) => return Ok(derived),
                    // Another writer published first: loop to read and verify it.
                    Err(e) if is_already_exists(&e) => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e.into()),
        };
        let readable_file = meta.is_file() || (meta.file_type().is_symlink() && pub_path.is_file());
        if !readable_file {
            return Err(CryptoError::KeyPathOccupied {
                path: pub_path.to_path_buf(),
            });
        }
        let stored = read_public_key(pub_path)?;
        if stored.to_bytes() == derived.to_bytes() {
            return Ok(stored);
        }
        tracing::warn!(
            "Public key at {:?} does not match the private seed; regenerating.",
            pub_path
        );
        assert_within_state_root(pub_path, keys_dir)?;
        if let Err(e) = replace_key_file(pub_path, derived_hex.as_bytes()) {
            // A concurrent repair can make the replace fail on some platforms; the next
            // pass re-reads what is on disk now.
            last_error = Some(e);
        }
    }
    Err(match last_error {
        Some(e) => e.into(),
        None => CryptoError::KeyPathOccupied {
            path: pub_path.to_path_buf(),
        },
    })
}

/// `Ok` when `path` is a regular file (not a link, directory or device).
fn require_regular_file(path: &Path) -> Result<(), CryptoError> {
    if fs::symlink_metadata(path)?.is_file() {
        Ok(())
    } else {
        Err(CryptoError::KeyPathOccupied {
            path: path.to_path_buf(),
        })
    }
}

/// Create the key file `path` holding `bytes`, never replacing anything already there.
///
/// The bytes are written and synced to a new temp file in the same directory (created
/// with `create_new`, user-only on Unix when `secret`), then published with
/// `fs::hard_link`, which fails with `AlreadyExists` if any entry (a file, a directory, a
/// symlink, dangling or not) has the final name and never follows a link there. Readers
/// therefore see either no file or the complete bytes. Hard links are used because std
/// has no portable no-replace rename (`fs::rename` replaces). Where the link fails for
/// any other reason (FAT/exFAT, some network shares) nothing is written under the final
/// name: the call fails with [`CryptoError::AtomicPublishUnavailable`] rather than
/// publishing a file that could be read before its bytes are complete.
///
/// `AlreadyExists` comes back as `CryptoError::Io` so callers can adopt the winner.
fn write_new_key_file(path: &Path, bytes: &[u8], secret: bool) -> Result<(), CryptoError> {
    publish_key_file(path, bytes, secret, false)
}

fn publish_key_file(
    path: &Path,
    bytes: &[u8],
    secret: bool,
    private_before_write: bool,
) -> Result<(), CryptoError> {
    key_write_hook(path, KeyWriteStage::BeforeCreate);
    let staged = stage_key_file(path, bytes, secret, private_before_write)?;
    key_write_hook(path, KeyWriteStage::Staged);
    let linked = link_no_replace(&staged, path);
    remove_staged(&staged);
    match linked {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e.into()),
        Err(source) => Err(CryptoError::AtomicPublishUnavailable {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// `true` when another writer already holds the final name.
fn is_already_exists(error: &CryptoError) -> bool {
    matches!(error, CryptoError::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists)
}

/// Remove a temp key file; a failure is logged, never silently dropped (the temp holds a
/// copy of the key until someone deletes it).
fn remove_staged(staged: &Path) {
    if let Err(e) = fs::remove_file(staged) {
        tracing::warn!(
            "Could not remove temporary key file {:?}: {}; delete it by hand.",
            staged,
            e
        );
    }
}

/// Atomically replace `path` with a regular file holding `bytes`. Used only to repair a
/// mismatched `public.pem`, where every honest writer writes the same derived bytes. A
/// link at `path` is replaced, its target is never written.
fn replace_key_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    key_write_hook(path, KeyWriteStage::BeforeCreate);
    let staged = stage_key_file(path, bytes, false, false)?;
    key_write_hook(path, KeyWriteStage::Staged);
    let renamed = fs::rename(&staged, path);
    if renamed.is_err() {
        remove_staged(&staged);
    }
    renamed
}

/// Open a brand-new file for writing; user-only from the first instant on Unix when `secret`.
#[cfg(windows)]
mod windows_acl;

fn open_new_key_file(
    path: &Path,
    secret: bool,
    protected_export: bool,
) -> std::io::Result<fs::File> {
    #[cfg(windows)]
    if protected_export {
        return windows_acl::create_user_only_file(path);
    }
    #[cfg(not(any(unix, windows)))]
    if protected_export {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Private export key permissions are unsupported on this platform",
        ));
    }
    #[cfg(unix)]
    let _ = protected_export;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    options.open(path)
}

/// Write `bytes` into a new, uniquely named temp file next to `path` and sync it.
/// Returns the temp path; on any failure the temp file is removed.
fn stage_key_file(
    path: &Path,
    bytes: &[u8],
    secret: bool,
    private_before_write: bool,
) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut attempts = 0;
    let (staged, mut file) = loop {
        let n = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
        match open_new_key_file(&candidate, secret, private_before_write) {
            Ok(file) => break (candidate, file),
            // A leftover from a crashed run with a reused pid: try the next name.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 16 => {
                attempts += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    match written {
        Ok(()) => Ok(staged),
        Err(e) => {
            remove_staged(&staged);
            Err(e)
        }
    }
}

/// Reuse an existing regular export key file or publish a fully written new one.
///
/// The path must name a single member of an existing key directory. A concurrent
/// creator adopts the published winner. Fresh private files start at 0600 on Unix
/// and require a protected current-user DACL before storing bytes on Windows.
/// Existing Windows ACLs are preserved to avoid re-exposing or locking out legacy
/// identities. The nominated key directory and its ancestors are trusted.
pub fn read_or_create_export_key_file(
    keys_dir: &Path,
    file_name: &str,
    secret: bool,
    generate: impl FnOnce() -> Vec<u8>,
) -> Result<Vec<u8>, CryptoError> {
    let path = keys_dir.join(file_name);
    if !file_name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        || path.file_name().and_then(|name| name.to_str()) != Some(file_name)
        || path.parent() != Some(keys_dir)
    {
        return Err(CryptoError::PathEscape {
            path,
            root: keys_dir.to_path_buf(),
        });
    }
    match fs::symlink_metadata(&path) {
        Ok(_) => read_export_key_file(&path, secret),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let bytes = generate();
            match publish_key_file(&path, &bytes, secret, secret) {
                Ok(()) => Ok(bytes),
                Err(error) if is_already_exists(&error) => read_export_key_file(&path, secret),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error.into()),
    }
}

fn export_regular_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn read_export_key_file(path: &Path, secret: bool) -> Result<Vec<u8>, CryptoError> {
    use std::io::Read;

    let slot = fs::symlink_metadata(path)?;
    let occupied = || CryptoError::KeyPathOccupied {
        path: path.to_path_buf(),
    };
    if !export_regular_file(&slot) {
        return Err(occupied());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path)?;
    let opened = file.metadata()?;
    if !export_regular_file(&opened) {
        return Err(occupied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if (opened.dev(), opened.ino()) != (slot.dev(), slot.ino()) {
            return Err(occupied());
        }
        if secret && opened.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Publish `staged` under `path` without replacing anything there (a hard link).
fn link_no_replace(staged: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(e) = key_write_hooks::link_failure(path) {
        return Err(e);
    }
    fs::hard_link(staged, path)
}

/// Points inside key-file creation where tests can pause a writer (0625).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyWriteStage {
    /// Nothing has been created for this key file yet.
    BeforeCreate,
    /// The new bytes are on disk but not yet complete under the final name.
    Staged,
}

/// No-op outside tests: production builds have no hook.
#[cfg(not(any(test, feature = "test-hooks")))]
#[inline(always)]
fn key_write_hook(_path: &Path, _stage: KeyWriteStage) {}

#[cfg(any(test, feature = "test-hooks"))]
fn key_write_hook(path: &Path, stage: KeyWriteStage) {
    key_write_hooks::fire(path, stage);
}

/// Integration-test seam (0625): from now on every no-replace publication of `path`
/// fails the way it does on a file system without hard links. Compiled only with the
/// `test-hooks` feature, which only the root crate's `[dev-dependencies]` enable; release
/// builds (`cargo auditable build --release --all-features` on the root package) never
/// see it.
#[cfg(feature = "test-hooks")]
pub fn fail_key_publication_for_tests(path: &Path) {
    key_write_hooks::fail_links_to(path);
}

/// Test-only registry of key-write pause points, keyed by the key file's final path so
/// tests in different temp directories never see each other's hooks (0625).
#[cfg(any(test, feature = "test-hooks"))]
mod key_write_hooks {
    use super::KeyWriteStage;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    pub(super) type Hook = Arc<dyn Fn() + Send + Sync>;
    static HOOKS: Mutex<Vec<(PathBuf, KeyWriteStage, Hook)>> = Mutex::new(Vec::new());
    static LINK_FAILURES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// From now on every no-replace publication of `path` fails the way it does on a
    /// file system without hard links.
    pub(super) fn fail_links_to(path: &Path) {
        LINK_FAILURES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
    }

    pub(super) fn link_failure(path: &Path) -> Option<std::io::Error> {
        LINK_FAILURES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|p| p == path)
            .then(|| {
                std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "hard links are not supported (forced by test)",
                )
            })
    }

    #[cfg(test)]
    pub(super) fn install(path: &Path, stage: KeyWriteStage, hook: Hook) {
        HOOKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((path.to_path_buf(), stage, hook));
    }

    pub(super) fn fire(path: &Path, stage: KeyWriteStage) {
        let matching: Vec<Hook> = HOOKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(p, s, _)| p == path && *s == stage)
            .map(|(_, _, h)| Arc::clone(h))
            .collect();
        for hook in matching {
            hook();
        }
    }
}

/// Best-effort user-only permissions on `private.key`.
///
/// Copied from `commands/web/mod.rs` `restrict_token_file_permissions`
/// (token-style `USERNAME` `(R,W)` as one argv element, not pid `:F`).
/// Do **not** DACL `public.pem` (verifying key, not a secret).
///
/// Unix: `0600` (fail-closed). Windows: `icacls /inheritance:r /grant:r`
/// with `{user}:(R,W)`; on failure warn and keep the file.
fn restrict_private_key_permissions(path: &Path) -> Result<(), CryptoError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600); // restrict_private_key_unix_0600
        fs::set_permissions(path, perms)?;
    }
    #[cfg(windows)]
    {
        // Residual: full Windows ACL APIs are heavier than warranted for
        // incidental-leak defense. Prefer `icacls` to grant the current user
        // only; on failure we keep the file and warn (do not claim 0600).
        if let Ok(user) = std::env::var("USERNAME") {
            let path_str = path.to_string_lossy();
            let status = std::process::Command::new("icacls")
                .args([
                    path_str.as_ref(),
                    "/inheritance:r",
                    "/grant:r",
                    &format!("{user}:(R,W)"),
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            match status {
                Ok(s) if s.success() => {}
                _ => {
                    tracing::warn!(
                        "Could not tighten Windows ACL on private key {}; \
                         file may inherit directory ACLs (same-user TCB residual)",
                        path.display()
                    );
                }
            }
        }
    }
    Ok(())
}

/// Read the hex public key from `public.pem` under `keys_dir`, if present.
pub fn read_public_key_hex(keys_dir: &Path) -> Result<Option<String>, CryptoError> {
    let pub_path = keys_dir.join("public.pem");
    if !pub_path.exists() {
        return Ok(None);
    }
    let pub_bytes = fs::read(&pub_path)?;
    let pub_str = String::from_utf8(pub_bytes)?;
    let hex = pub_str.trim().to_ascii_lowercase();
    Ok(Some(hex))
}

// Accepted residuals of key-file creation (0625). Creation refuses any existing entry at
// the final name (including a dangling symlink) and never writes through a link, but this
// is not a complete TOCTOU defence:
// - a swap of the keys directory itself or any ancestor between checks and writes is not
//   prevented (that needs handle-relative `openat`-style calls; a platform track);
// - reads (`read_private_key`, `read_public_key`, `read_public_key_hex`) still follow
//   symlinks, including ones that resolve inside the root;
// - on Windows a new `private.key` has inherited ACLs until `icacls` narrows them, just
//   after publication;
// - a run that crashes between staging and publication can leave a `.<name>.<pid>.<n>.tmp`
//   file in the keys directory (user-only on Unix);
// - the legacy `private.pem` rename is unchanged;
// - an attacker running as the same user can read or replace the keys anyway.
pub(crate) fn assert_within_state_root(path: &Path, root: &Path) -> Result<(), CryptoError> {
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // If the target already exists, canonicalize the full path to resolve
    // any symlink. A symlink pointing outside the root would canonicalize
    // to an external path and be rejected.
    let canonical_path = if path.exists() {
        path.canonicalize()
            .unwrap_or_else(|_| parent_plus_name(path))
    } else {
        parent_plus_name(path)
    };
    if !canonical_path.starts_with(&canonical_root) {
        return Err(CryptoError::PathEscape {
            path: path.to_path_buf(),
            root: root.to_path_buf(),
        });
    }
    Ok(())
}

fn parent_plus_name(path: &Path) -> PathBuf {
    if let Some(parent) = path.parent() {
        let mut canon = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        if let Some(name) = path.file_name() {
            canon.push(name);
        }
        canon
    } else {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }
}

fn read_private_key(path: &Path) -> Result<SigningKey, CryptoError> {
    let priv_bytes = fs::read(path)?;
    let priv_str = String::from_utf8(priv_bytes)?;
    let priv_decoded = hex::decode(priv_str.trim())?;
    let priv_array: [u8; 32] = priv_decoded
        .as_slice()
        .try_into()
        .map_err(CryptoError::InvalidPrivateKeySize)?;
    Ok(SigningKey::from_bytes(&priv_array))
}

fn read_public_key(path: &Path) -> Result<VerifyingKey, CryptoError> {
    let pub_bytes = fs::read(path)?;
    let pub_str = String::from_utf8(pub_bytes)?;
    let pub_decoded = hex::decode(pub_str.trim())?;
    let pub_array: [u8; 32] = pub_decoded
        .as_slice()
        .try_into()
        .map_err(CryptoError::InvalidPublicKeySize)?;
    VerifyingKey::from_bytes(&pub_array).map_err(CryptoError::InvalidVerifyingKey)
}

pub fn verify_keypair_consistency(signing_key: &SigningKey, verifying_key: &VerifyingKey) -> bool {
    signing_key.verifying_key().to_bytes() == verifying_key.to_bytes()
}

/// NFC-normalize a string (used for entity + author in the signed payload).
pub fn nfc_normalize(s: &str) -> String {
    s.nfc().collect()
}

/// Sanitize free-text for the signed form: replace bare newlines with space,
/// refuse control chars other than TAB.
fn sanitize_free_text(s: &str) -> Result<String, SignatureVerifyError> {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\n' | '\r' => out.push(' '),
            c if c == '\t' || !c.is_control() => out.push(c),
            _ => return Err(SignatureVerifyError::ForbiddenControlChar),
        }
    }
    Ok(out)
}

/// Encode the canonical v1 payload (byte-identical to historical production).
pub fn encode_v1_payload(
    tx_id: &str,
    category: &str,
    summary: &str,
    reason: &str,
    committed_at: &str,
) -> String {
    format!(
        "tx_id:{}\ncategory:{}\nsummary:{}\nreason:{}\ncommitted_at:{}",
        tx_id, category, summary, reason, committed_at
    )
}

/// Encode the frozen v2 canonical payload (exact field order, one line each).
pub fn encode_v2_payload(input: &LedgerSignInput) -> Result<String, SignatureVerifyError> {
    let entity = sanitize_free_text(&nfc_normalize(&input.entity))?;
    let author = sanitize_free_text(&nfc_normalize(&input.author))?;
    let summary = sanitize_free_text(&input.summary)?;
    let reason = sanitize_free_text(&input.reason)?;
    let risk = sanitize_free_text(&input.risk)?;
    let related_tickets = sanitize_free_text(&input.related_tickets)?;
    let origin = sanitize_free_text(&input.origin)?;

    Ok(format!(
        "sig_version:2\ntx_id:{}\ncategory:{}\nsummary:{}\nreason:{}\ncommitted_at:{}\nentity:{}\nchange_type:{}\nentry_type:{}\nauthor:{}\nrisk:{}\nis_breaking:{}\nrelated_tickets:{}\norigin:{}",
        input.tx_id,
        input.category,
        summary,
        reason,
        input.committed_at,
        entity,
        input.change_type,
        input.entry_type,
        author,
        risk,
        if input.is_breaking { "true" } else { "false" },
        related_tickets,
        origin,
    ))
}

/// SHA-256 hex of the canonical payload bytes (used for v2 entry_hash only).
pub fn content_digest_hex(payload_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(payload_bytes);
    hex::encode(hasher.finalize())
}

/// Derive `entity_normalized` the same way transaction commit does, for verify.
///
/// Uses [`crate::path::normalize_relative_path`] against a fixed synthetic
/// repo root so verify does not need a live layout.
pub fn derive_entity_normalized(entity: &str) -> Option<String> {
    let nfc_entity = nfc_normalize(entity);
    // Synthetic absolute root so lexical cleanup works without a real tree.
    #[cfg(windows)]
    let root = Path::new(r"C:\__ledgerful_verify_root__");
    #[cfg(not(windows))]
    let root = Path::new("/__ledgerful_verify_root__");
    crate::path::normalize_relative_path(root, &nfc_entity).ok()
}

/// Consistency check for `entity_normalized` (not signed; derive-at-verify).
///
/// Recomputes with the production path normalizer (phase0). Case-only differences
/// are accepted, as `TransactionManager::entity_normalized` lowercases the path
/// on a case-insensitive file system. Outside ASCII only that very form counts
/// (0805), as other characters can have the same lowercase.
/// A mutated garbage value fails.
pub fn entity_normalized_consistent(entity: &str, entity_normalized: &str) -> bool {
    let Some(derived) = derive_entity_normalized(entity) else {
        // Entity cannot be path-normalized (escape/UNC). Fall back to strict
        // NFC slash equality only — never ignore_case alone (codex P1).
        let nfc_entity = nfc_normalize(entity);
        let entity_slash = nfc_entity.replace('\\', "/");
        let norm_slash = entity_normalized.replace('\\', "/");
        return entity_slash == norm_slash;
    };
    let norm_slash = entity_normalized.replace('\\', "/");
    derived.eq_ignore_ascii_case(&norm_slash) || derived.to_lowercase() == norm_slash
}

/// Sign a new production ledger entry as v2.
pub fn sign_ledger_entry_v2(
    input: &LedgerSignInput,
) -> Result<(Option<String>, Option<String>), CryptoError> {
    let keys_dir = get_keys_dir()?;
    sign_ledger_entry_in_v2(&keys_dir, input)
}

/// Sign with an explicit keys directory using the v2 payload.
pub fn sign_ledger_entry_in_v2(
    keys_dir: &Path,
    input: &LedgerSignInput,
) -> Result<(Option<String>, Option<String>), CryptoError> {
    let mut v2_input = input.clone();
    v2_input.sig_version = CURRENT_LEDGER_SIG_VERSION;
    let (signing_key, verifying_key) = get_or_create_keys_in(keys_dir)?;

    if !verify_keypair_consistency(&signing_key, &verifying_key) {
        return Err(CryptoError::KeypairMismatch);
    }

    let payload = encode_v2_payload(&v2_input).map_err(CryptoError::Encode)?;
    let signature = signing_key.sign(payload.as_bytes());
    let sig_hex = hex::encode(signature.to_bytes());
    let pub_hex = hex::encode(verifying_key.to_bytes());
    Ok((Some(sig_hex), Some(pub_hex)))
}

/// Legacy five-field sign (v1). Kept for dual-verify test fixtures and
/// disaster-recovery only. **Production call sites must use v2.**
pub fn sign_ledger_entry(
    tx_id: &str,
    category: &str,
    summary: &str,
    reason: &str,
    committed_at: &str,
) -> Result<(Option<String>, Option<String>), CryptoError> {
    let keys_dir = get_keys_dir()?;
    sign_ledger_entry_in(&keys_dir, tx_id, category, summary, reason, committed_at)
}

/// Legacy five-field sign (v1). See [`sign_ledger_entry`].
pub fn sign_ledger_entry_in(
    keys_dir: &Path,
    tx_id: &str,
    category: &str,
    summary: &str,
    reason: &str,
    committed_at: &str,
) -> Result<(Option<String>, Option<String>), CryptoError> {
    let (signing_key, verifying_key) = get_or_create_keys_in(keys_dir)?;

    if !verify_keypair_consistency(&signing_key, &verifying_key) {
        return Err(CryptoError::KeypairMismatch);
    }

    let payload = encode_v1_payload(tx_id, category, summary, reason, committed_at);
    let signature = signing_key.sign(payload.as_bytes());
    let sig_hex = hex::encode(signature.to_bytes());
    let pub_hex = hex::encode(verifying_key.to_bytes());
    Ok((Some(sig_hex), Some(pub_hex)))
}

/// v1 entry_hash (unchanged): `SHA256(tx_id || signature_hex || prev_hash)`.
pub fn compute_entry_hash(tx_id: &str, signature_hex: &str, prev_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tx_id.as_bytes());
    hasher.update(signature_hex.as_bytes());
    hasher.update(prev_hash.as_bytes());
    hex::encode(hasher.finalize())
}

/// Version-aware entry hash. Dual-verify and chain walk select by stored
/// `sig_version`.
///
/// - v1: `SHA256(tx_id || signature_hex || prev_hash)`
/// - v2: `SHA256("v" || version || "\n" || content_digest_hex || "\n" || signature_hex || "\n" || prev_hash)`
pub fn compute_entry_hash_versioned(
    sig_version: u32,
    tx_id: &str,
    content_digest_hex: Option<&str>,
    signature_hex: &str,
    prev_hash: &str,
) -> String {
    if sig_version <= LEDGER_SIG_VERSION_V1 {
        return compute_entry_hash(tx_id, signature_hex, prev_hash);
    }
    let digest = content_digest_hex.unwrap_or("");
    let mut hasher = Sha256::new();
    hasher.update(b"v");
    hasher.update(sig_version.to_string().as_bytes());
    hasher.update(b"\n");
    hasher.update(digest.as_bytes());
    hasher.update(b"\n");
    hasher.update(signature_hex.as_bytes());
    hasher.update(b"\n");
    hasher.update(prev_hash.as_bytes());
    hex::encode(hasher.finalize())
}

/// Compute entry hash from a full entry (encodes payload for content_digest).
///
/// v2 encode failures (forbidden control chars, etc.) return `Err` — never an
/// empty digest that would silently collide under chain linkage.
pub fn compute_entry_hash_for_entry(entry: &LedgerEntry) -> Result<String, SignatureVerifyError> {
    let sig_hex = entry.signature.as_deref().unwrap_or("");
    let prev = entry.prev_hash.as_deref().unwrap_or("");
    if entry.sig_version <= LEDGER_SIG_VERSION_V1 {
        return Ok(compute_entry_hash(&entry.tx_id, sig_hex, prev));
    }
    let input = LedgerSignInput::from_entry(entry);
    let payload = encode_v2_payload(&input)?;
    let digest = content_digest_hex(payload.as_bytes());
    Ok(compute_entry_hash_versioned(
        entry.sig_version,
        &entry.tx_id,
        Some(&digest),
        sig_hex,
        prev,
    ))
}

/// Canonical chain-head signing payload, shared between signing and
/// verification so the format cannot drift.
fn chain_head_payload(latest_entry_hash: &str, genesis: &str, length: i64) -> String {
    format!(
        "chain_head:{}\nlatest_entry_hash:{}\ngenesis:{}\nlength:{}",
        "chain_head", latest_entry_hash, genesis, length
    )
}

pub fn sign_chain_head(
    keys_dir: &Path,
    latest_entry_hash: &str,
    genesis: &str,
    length: i64,
) -> Result<(Option<String>, Option<String>), CryptoError> {
    let (signing_key, verifying_key) = get_or_create_keys_in(keys_dir)?;

    if !verify_keypair_consistency(&signing_key, &verifying_key) {
        return Err(CryptoError::KeypairMismatchChainHead);
    }

    let payload = chain_head_payload(latest_entry_hash, genesis, length);

    let signature = signing_key.sign(payload.as_bytes());
    let sig_hex = hex::encode(signature.to_bytes());
    let pub_hex = hex::encode(verifying_key.to_bytes());

    Ok((Some(sig_hex), Some(pub_hex)))
}

pub fn verify_chain_head(
    latest_entry_hash: &str,
    genesis: &str,
    length: i64,
    signature_hex: &str,
    public_key_hex: &str,
) -> bool {
    verify_chain_head_with_result(
        latest_entry_hash,
        genesis,
        length,
        signature_hex,
        public_key_hex,
    )
    .is_ok()
}

fn verify_chain_head_with_result(
    latest_entry_hash: &str,
    genesis: &str,
    length: i64,
    signature_hex: &str,
    public_key_hex: &str,
) -> Result<(), ChainHeadVerifyError> {
    let payload = chain_head_payload(latest_entry_hash, genesis, length);

    let pub_decoded = hex::decode(public_key_hex)
        .map_err(|e| ChainHeadVerifyError::InvalidPublicKey(ChainHeadVerifySource::Hex(e)))?;
    let pub_array: [u8; 32] = pub_decoded
        .as_slice()
        .try_into()
        .map_err(|e| ChainHeadVerifyError::InvalidPublicKey(ChainHeadVerifySource::Length(e)))?;
    let verifying_key = VerifyingKey::from_bytes(&pub_array)
        .map_err(|e| ChainHeadVerifyError::InvalidPublicKey(ChainHeadVerifySource::Dalek(e)))?;

    let sig_decoded = hex::decode(signature_hex)
        .map_err(|e| ChainHeadVerifyError::InvalidSignature(ChainHeadVerifySource::Hex(e)))?;
    let sig_array: [u8; 64] = sig_decoded
        .as_slice()
        .try_into()
        .map_err(|e| ChainHeadVerifyError::InvalidSignature(ChainHeadVerifySource::Length(e)))?;
    let signature = Signature::from_bytes(&sig_array);

    verifying_key
        .verify(payload.as_bytes(), &signature)
        .map_err(|e| ChainHeadVerifyError::VerificationFailed(ChainHeadVerifySource::Dalek(e)))?;
    Ok(())
}

/// Legacy five-field verify (v1 only). Prefer [`verify_entry_signature`].
pub fn verify_signature(
    tx_id: &str,
    category: &str,
    summary: &str,
    reason: &str,
    committed_at: &str,
    signature_hex: &str,
    public_key_hex: &str,
) -> bool {
    verify_signature_with_result(
        tx_id,
        category,
        summary,
        reason,
        committed_at,
        signature_hex,
        public_key_hex,
    )
    .is_ok()
}

fn verify_signature_with_result(
    tx_id: &str,
    category: &str,
    summary: &str,
    reason: &str,
    committed_at: &str,
    signature_hex: &str,
    public_key_hex: &str,
) -> Result<(), SignatureVerifyError> {
    let payload = encode_v1_payload(tx_id, category, summary, reason, committed_at);
    verify_payload_bytes(payload.as_bytes(), signature_hex, public_key_hex)
}

fn verify_payload_bytes(
    payload: &[u8],
    signature_hex: &str,
    public_key_hex: &str,
) -> Result<(), SignatureVerifyError> {
    let pub_bytes =
        hex::decode(public_key_hex).map_err(SignatureVerifyError::InvalidPublicKeyEncoding)?;
    let pub_array: [u8; 32] = pub_bytes
        .as_slice()
        .try_into()
        .map_err(SignatureVerifyError::InvalidPublicKeyLength)?;
    let verifying_key = VerifyingKey::from_bytes(&pub_array)
        .map_err(SignatureVerifyError::InvalidPublicKeyMaterial)?;

    let sig_bytes =
        hex::decode(signature_hex).map_err(SignatureVerifyError::InvalidSignatureEncoding)?;
    let sig_array: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(SignatureVerifyError::InvalidSignatureLength)?;
    let signature = Signature::from_bytes(&sig_array);

    verifying_key
        .verify(payload, &signature)
        .map_err(SignatureVerifyError::SignatureMismatch)?;
    Ok(())
}

/// Dual-verify by **stored** `sig_version` only (never try both).
pub fn verify_entry_signature(
    input: &LedgerSignInput,
    signature_hex: &str,
    public_key_hex: &str,
) -> bool {
    verify_entry_signature_with_result(input, signature_hex, public_key_hex).is_ok()
}

/// Verify a [`LedgerEntry`]'s stored signature against its stored `sig_version`.
pub fn verify_ledger_entry_signature(entry: &LedgerEntry) -> bool {
    let (Some(sig), Some(pub_key)) = (&entry.signature, &entry.public_key) else {
        return false;
    };
    let input = LedgerSignInput::from_entry(entry);
    verify_entry_signature(&input, sig, pub_key)
}

pub fn verify_entry_signature_with_result(
    input: &LedgerSignInput,
    signature_hex: &str,
    public_key_hex: &str,
) -> Result<(), SignatureVerifyError> {
    // v2: entity_normalized consistency (derived, not signed).
    if input.sig_version >= LEDGER_SIG_VERSION_V2
        && !entity_normalized_consistent(&input.entity, &input.entity_normalized)
    {
        return Err(SignatureVerifyError::EntityNormalizedMismatch);
    }

    let payload = if input.sig_version <= LEDGER_SIG_VERSION_V1 {
        encode_v1_payload(
            &input.tx_id,
            &input.category,
            &input.summary,
            &input.reason,
            &input.committed_at,
        )
    } else {
        encode_v2_payload(input)?
    };
    verify_payload_bytes(payload.as_bytes(), signature_hex, public_key_hex)
}

/// Whether a stored public key is one of the pinned keys. Surrounding space and
/// letter case do not count. This says nothing about a signature.
pub fn is_trusted_public_key(public_key_hex: &str, trusted_public_keys: &[String]) -> bool {
    let key_norm = public_key_hex.trim().to_ascii_lowercase();
    trusted_public_keys
        .iter()
        .any(|k| k.trim().to_ascii_lowercase() == key_norm)
}

/// Classify a signature with optional trusted-key pin list and min_sig_version.
pub fn classify_entry_signature(
    entry: &LedgerEntry,
    trusted_public_keys: &[String],
    min_sig_version: u32,
) -> SignatureTrustStatus {
    match (&entry.signature, &entry.public_key) {
        (Some(sig), Some(pub_key)) => {
            if entry.sig_version < min_sig_version {
                return SignatureTrustStatus::Invalid;
            }
            let input = LedgerSignInput::from_entry(entry);
            if !verify_entry_signature(&input, sig, pub_key) {
                return SignatureTrustStatus::Invalid;
            }
            if is_trusted_public_key(pub_key, trusted_public_keys) {
                SignatureTrustStatus::ValidTrusted
            } else {
                SignatureTrustStatus::ValidUnknownKey
            }
        }
        (Some(_), None) => SignatureTrustStatus::Unsigned,
        (None, Some(_)) => SignatureTrustStatus::Unsigned,
        (None, None) => SignatureTrustStatus::Unsigned,
    }
}

/// Validate a trusted public key hex string (64 hex chars). Returns lowercase.
pub fn normalize_trusted_public_key(raw: &str) -> Result<String, TrustedKeyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TrustedKeyError::Empty);
    }
    if trimmed.contains("BEGIN") || trimmed.contains('-') {
        return Err(TrustedKeyError::Pem);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.len() != 64 {
        return Err(TrustedKeyError::Length(lower.len()));
    }
    if !lower.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(TrustedKeyError::NonHex);
    }
    Ok(lower)
}

#[derive(Debug, thiserror::Error)]
pub enum SignatureVerifyError {
    #[error("public key is not valid hex")]
    InvalidPublicKeyEncoding(#[source] hex::FromHexError),
    #[error("public key has unexpected length")]
    InvalidPublicKeyLength(#[source] std::array::TryFromSliceError),
    #[error("public key bytes are not a valid Ed25519 verifying key")]
    InvalidPublicKeyMaterial(#[source] SignatureError),
    #[error("signature is not valid hex")]
    InvalidSignatureEncoding(#[source] hex::FromHexError),
    #[error("signature has unexpected length")]
    InvalidSignatureLength(#[source] std::array::TryFromSliceError),
    #[error("signature does not verify against stored payload")]
    SignatureMismatch(#[source] SignatureError),
    #[error("free-text field contains forbidden control characters")]
    ForbiddenControlChar,
    #[error("entity_normalized is inconsistent with entity")]
    EntityNormalizedMismatch,
}

#[derive(Debug, thiserror::Error)]
enum ChainHeadVerifySource {
    #[error(transparent)]
    Hex(hex::FromHexError),
    #[error(transparent)]
    Length(std::array::TryFromSliceError),
    #[error(transparent)]
    Dalek(SignatureError),
}

#[derive(Debug, thiserror::Error)]
enum ChainHeadVerifyError {
    #[error("chain head public key is not valid")]
    InvalidPublicKey(#[source] ChainHeadVerifySource),
    #[error("chain head signature is not valid")]
    InvalidSignature(#[source] ChainHeadVerifySource),
    #[error("chain head signature does not verify")]
    VerificationFailed(#[source] ChainHeadVerifySource),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Category, ChangeType, EntryType};

    #[test]
    fn unix_key_mode_0600() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("private.key");
        fs::write(&path, b"test-key-material").unwrap();
        restrict_private_key_permissions(&path).unwrap();
        assert!(
            path.exists(),
            "helper must keep the file (fail-open on Windows ACL)"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "Unix private.key must be user-only 0600");
        }
        #[cfg(not(unix))]
        {
            let src = include_str!("crypto.rs");
            let needle = format!("{}{}", "restrict_private_key_unix_", "0600");
            assert!(
                src.contains(&needle),
                "Unix 0o600 arm must remain in restrict_private_key_permissions"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_key_acl_smoke() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("private.key");
        fs::write(&path, b"test-key-material").unwrap();
        restrict_private_key_permissions(&path).unwrap();
        assert!(
            path.exists(),
            "fail-open: private.key must remain after ACL attempt"
        );

        let user = std::env::var("USERNAME").expect("USERNAME is set on Windows");
        let output = std::process::Command::new("icacls")
            .arg(&path)
            .output()
            .expect("icacls listing");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stdout_l = stdout.to_ascii_lowercase();
        let user_l = user.to_ascii_lowercase();
        assert!(
            stdout_l.contains(&user_l),
            "ACL listing should include current user {user}: {stdout}"
        );
        assert!(
            stdout.contains("(R,W)") || (stdout.contains("(R)") && stdout.contains("(W)")),
            "ACL listing should show (R,W) grant: {stdout}"
        );
    }

    #[test]
    fn read_private_key_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let seed = [1u8; 32];
        let path = tmp.path().join("private.key");
        fs::write(&path, hex::encode(seed)).unwrap();
        let key = read_private_key(&path).unwrap();
        assert_eq!(key.to_bytes(), seed);
    }

    fn temp_keys_dir() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let keys_dir = temp.path().join(".ledgerful").join("keys");
        fs::create_dir_all(&keys_dir).unwrap();
        (temp, keys_dir)
    }

    fn sample_v2_input() -> LedgerSignInput {
        LedgerSignInput {
            sig_version: 2,
            tx_id: "tx-abc".to_string(),
            category: "FEATURE".to_string(),
            summary: "add feature".to_string(),
            reason: "needed".to_string(),
            committed_at: "2026-07-22T00:00:00Z".to_string(),
            entity: "src/main.rs".to_string(),
            change_type: "MODIFY".to_string(),
            entry_type: "IMPLEMENTATION".to_string(),
            author: "Ada Lovelace".to_string(),
            risk: "LOW".to_string(),
            is_breaking: false,
            related_tickets: "TICKET-1".to_string(),
            origin: "LOCAL".to_string(),
            entity_normalized: "src/main.rs".to_string(),
        }
    }

    fn entry_from_v2_pairs(
        input: &LedgerSignInput,
        signature: Option<String>,
        public_key: Option<String>,
    ) -> LedgerEntry {
        LedgerEntry {
            id: 1,
            tx_id: input.tx_id.clone(),
            category: Category::Feature,
            entry_type: EntryType::Implementation,
            entity: input.entity.clone(),
            entity_normalized: input.entity_normalized.clone(),
            change_type: ChangeType::Modify,
            summary: input.summary.clone(),
            reason: input.reason.clone(),
            is_breaking: false,
            committed_at: input.committed_at.clone(),
            verification_status: None,
            verification_basis: None,
            outcome_notes: None,
            origin: input.origin.clone(),
            trace_id: None,
            signature,
            public_key,
            risk: Some(input.risk.clone()),
            related_tickets: Some(input.related_tickets.clone()),
            author: input.author.clone(),
            observed: None,
            prev_hash: None,
            sig_version: input.sig_version,
        }
    }

    #[test]
    fn assert_within_state_root_rejects_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".ledgerful").join("keys");
        fs::create_dir_all(&root).unwrap();
        let escaped = tmp.path().join(".ledgerful").join("evil.key");
        let result = assert_within_state_root(&escaped, &root);
        assert!(result.is_err());
    }

    #[test]
    fn assert_within_state_root_rejects_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".ledgerful").join("keys");
        fs::create_dir_all(&root).unwrap();

        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "escaped").unwrap();
        let symlink_path = root.join("public.pem");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &symlink_path).unwrap();
            let result = assert_within_state_root(&symlink_path, &root);
            assert!(
                result.is_err(),
                "symlink pointing outside root must be rejected"
            );
        }
        #[cfg(not(unix))]
        {
            fs::write(&symlink_path, "ok").unwrap();
            let result = assert_within_state_root(&symlink_path, &root);
            assert!(result.is_ok(), "existing file inside root must pass");
        }
    }

    #[test]
    fn legacy_private_pem_is_migrated_to_private_key() {
        let (_temp, keys_dir) = temp_keys_dir();

        let seed = [2u8; 32];
        let signing_key = SigningKey::from_bytes(&seed);
        let verifying_key = signing_key.verifying_key();

        fs::write(keys_dir.join("private.pem"), hex::encode(seed)).unwrap();
        fs::write(
            keys_dir.join("public.pem"),
            hex::encode(verifying_key.to_bytes()),
        )
        .unwrap();

        let (loaded_signing, loaded_verifying) = get_or_create_keys_in(&keys_dir).unwrap();

        assert_eq!(loaded_signing.to_bytes(), seed);
        assert_eq!(loaded_verifying.to_bytes(), verifying_key.to_bytes());

        assert!(
            keys_dir.join("private.key").exists(),
            "private.key should exist after migration"
        );
        assert!(
            !keys_dir.join("private.pem").exists(),
            "private.pem should be removed after migration"
        );
        assert!(keys_dir.join("public.pem").exists());
    }

    #[test]
    fn fresh_install_creates_private_key_only() {
        let (_temp, keys_dir) = temp_keys_dir();

        assert!(!keys_dir.join("private.pem").exists());
        assert!(!keys_dir.join("private.key").exists());

        let (signing_key, verifying_key) = get_or_create_keys_in(&keys_dir).unwrap();

        assert!(keys_dir.join("private.key").exists());
        assert!(!keys_dir.join("private.pem").exists());
        assert!(keys_dir.join("public.pem").exists());

        assert_eq!(
            verifying_key.to_bytes(),
            signing_key.verifying_key().to_bytes()
        );
    }

    #[test]
    fn existing_private_key_is_not_clobbered_by_legacy_file() {
        let (_temp, keys_dir) = temp_keys_dir();

        let new_seed = [3u8; 32];
        let new_signing = SigningKey::from_bytes(&new_seed);
        let new_verifying = new_signing.verifying_key();

        let legacy_seed = [4u8; 32];

        fs::write(keys_dir.join("private.key"), hex::encode(new_seed)).unwrap();
        fs::write(
            keys_dir.join("public.pem"),
            hex::encode(new_verifying.to_bytes()),
        )
        .unwrap();
        fs::write(keys_dir.join("private.pem"), hex::encode(legacy_seed)).unwrap();

        let (loaded_signing, loaded_verifying) = get_or_create_keys_in(&keys_dir).unwrap();

        assert_eq!(
            loaded_signing.to_bytes(),
            new_seed,
            "private.key must not be clobbered"
        );
        assert_eq!(loaded_verifying.to_bytes(), new_verifying.to_bytes());

        if keys_dir.join("private.pem").exists() {
            assert!(keys_dir.join("private.key").exists());
        }
    }

    #[test]
    fn verify_keypair_consistency_true_for_matching_pair() {
        let signing_key = SigningKey::from_bytes(&[21u8; 32]);
        let verifying_key = signing_key.verifying_key();
        assert!(verify_keypair_consistency(&signing_key, &verifying_key));
    }

    #[test]
    fn verify_keypair_consistency_false_for_mismatched_pair() {
        let signing_key = SigningKey::from_bytes(&[21u8; 32]);
        let other_signing_key = SigningKey::from_bytes(&[22u8; 32]);
        let verifying_key = other_signing_key.verifying_key();
        assert!(!verify_keypair_consistency(&signing_key, &verifying_key));
    }

    #[test]
    fn v2_encode_is_deterministic_and_ordered() {
        let input = sample_v2_input();
        let a = encode_v2_payload(&input).unwrap();
        let b = encode_v2_payload(&input).unwrap();
        assert_eq!(a, b);
        let lines: Vec<&str> = a.lines().collect();
        assert_eq!(lines[0], "sig_version:2");
        assert_eq!(lines[1], "tx_id:tx-abc");
        assert_eq!(lines[6], "entity:src/main.rs");
        assert_eq!(lines[11], "is_breaking:false");
        assert_eq!(lines[13], "origin:LOCAL");
        assert_eq!(lines.len(), 14);
        assert!(!a.ends_with('\n'));
    }

    #[test]
    fn v2_sign_verify_canary() {
        let (_temp, keys_dir) = temp_keys_dir();
        let input = sample_v2_input();
        let (sig, pub_key) = sign_ledger_entry_in_v2(&keys_dir, &input).unwrap();
        let sig = sig.unwrap();
        let pub_key = pub_key.unwrap();
        assert!(verify_entry_signature(&input, &sig, &pub_key));
    }

    #[test]
    #[allow(clippy::type_complexity)]
    fn v2_mutation_of_each_integrity_field_fails_verify() {
        let (_temp, keys_dir) = temp_keys_dir();
        let base = sample_v2_input();
        let (sig, pub_key) = sign_ledger_entry_in_v2(&keys_dir, &base).unwrap();
        let sig = sig.unwrap();
        let pub_key = pub_key.unwrap();

        let mutators: Vec<(&str, Box<dyn Fn(&mut LedgerSignInput)>)> = vec![
            ("tx_id", Box::new(|i| i.tx_id = "mutated".into())),
            ("category", Box::new(|i| i.category = "BUGFIX".into())),
            ("summary", Box::new(|i| i.summary = "mutated".into())),
            ("reason", Box::new(|i| i.reason = "mutated".into())),
            (
                "committed_at",
                Box::new(|i| i.committed_at = "2099-01-01T00:00:00Z".into()),
            ),
            ("entity", Box::new(|i| i.entity = "src/other.rs".into())),
            ("change_type", Box::new(|i| i.change_type = "CREATE".into())),
            (
                "entry_type",
                Box::new(|i| i.entry_type = "ARCHITECTURE".into()),
            ),
            ("author", Box::new(|i| i.author = "Eve".into())),
            ("risk", Box::new(|i| i.risk = "CRITICAL".into())),
            ("is_breaking", Box::new(|i| i.is_breaking = true)),
            (
                "related_tickets",
                Box::new(|i| i.related_tickets = "OTHER".into()),
            ),
            ("origin", Box::new(|i| i.origin = "SIBLING".into())),
        ];

        for (name, mutate) in mutators {
            let mut mutated = base.clone();
            mutate(&mut mutated);
            // Keep entity_normalized consistent (production path normalizer)
            // so we isolate the signed-field failure, not the consistency check.
            mutated.entity_normalized =
                derive_entity_normalized(&mutated.entity).unwrap_or_else(|| mutated.entity.clone());
            assert!(
                !verify_entry_signature(&mutated, &sig, &pub_key),
                "mutating {name} must fail verify"
            );
        }
    }

    #[test]
    fn entity_normalized_mismatch_fails_v2() {
        let (_temp, keys_dir) = temp_keys_dir();
        let mut input = sample_v2_input();
        let (sig, pub_key) = sign_ledger_entry_in_v2(&keys_dir, &input).unwrap();
        let sig = sig.unwrap();
        let pub_key = pub_key.unwrap();
        input.entity_normalized = "TAMPERED/path.rs".to_string();
        assert!(!verify_entry_signature(&input, &sig, &pub_key));
    }

    #[test]
    fn entity_normalized_uses_production_path_normalizer() {
        // Phase0: derive-at-verify with the same normalizer as commit.
        assert!(entity_normalized_consistent(
            "./src/../src/main.rs",
            "src/main.rs"
        ));
        assert!(entity_normalized_consistent("src\\main.rs", "src/main.rs"));
        // Case-only differences accepted (case-insensitive FS lowercases at commit).
        assert!(entity_normalized_consistent("Src/Main.rs", "src/main.rs"));
        assert!(entity_normalized_consistent(
            "Übung/Café.rs",
            "übung/café.rs"
        ));
        assert!(!entity_normalized_consistent("Übung.rs", "ubung.rs"));
        // The Kelvin sign is `k` in lowercase.
        assert!(!entity_normalized_consistent("kilo.rs", "\u{212A}ilo.rs"));
        // Garbage normalized value must fail even if it shares a prefix.
        assert!(!entity_normalized_consistent(
            "src/main.rs",
            "TAMPERED/path.rs"
        ));
        // Case-only mismatch on a different path must fail.
        assert!(!entity_normalized_consistent("src/main.rs", "src/other.rs"));
    }

    #[test]
    fn v1_historical_still_verifies() {
        let (_temp, keys_dir) = temp_keys_dir();
        let (sig, pub_key) = sign_ledger_entry_in(
            &keys_dir,
            "tx-v1",
            "FEATURE",
            "summary",
            "reason",
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        let sig = sig.unwrap();
        let pub_key = pub_key.unwrap();
        assert!(verify_signature(
            "tx-v1",
            "FEATURE",
            "summary",
            "reason",
            "2026-01-01T00:00:00Z",
            &sig,
            &pub_key
        ));
        let input = LedgerSignInput {
            sig_version: 1,
            tx_id: "tx-v1".into(),
            category: "FEATURE".into(),
            summary: "summary".into(),
            reason: "reason".into(),
            committed_at: "2026-01-01T00:00:00Z".into(),
            entity: "x".into(),
            change_type: "MODIFY".into(),
            entry_type: "IMPLEMENTATION".into(),
            author: "a".into(),
            risk: String::new(),
            is_breaking: false,
            related_tickets: String::new(),
            origin: "LOCAL".into(),
            entity_normalized: "x".into(),
        };
        assert!(verify_entry_signature(&input, &sig, &pub_key));
        // Dual-verify must not accept v1 sig under v2 version.
        let mut v2 = input.clone();
        v2.sig_version = 2;
        assert!(!verify_entry_signature(&v2, &sig, &pub_key));
    }

    #[test]
    fn entry_hash_v1_and_v2_differ() {
        let v1 = compute_entry_hash("tx", "sig", "prev");
        let v2 = compute_entry_hash_versioned(2, "tx", Some("digest"), "sig", "prev");
        assert_ne!(v1, v2);
        assert_eq!(
            compute_entry_hash_versioned(1, "tx", None, "sig", "prev"),
            v1
        );
    }

    #[test]
    fn current_sig_version_is_v2() {
        assert_eq!(CURRENT_LEDGER_SIG_VERSION, 2);
    }

    #[test]
    fn enum_display_is_screaming_snake() {
        assert_eq!(Category::Feature.to_string(), "FEATURE");
        assert_eq!(ChangeType::Modify.to_string(), "MODIFY");
        assert_eq!(EntryType::Implementation.to_string(), "IMPLEMENTATION");
        assert_eq!(EntryType::Architecture.to_string(), "ARCHITECTURE");
        assert_eq!(ChangeType::Create.to_string(), "CREATE");
    }

    #[test]
    fn trusted_key_classification() {
        let (_temp, keys_dir) = temp_keys_dir();
        let input = sample_v2_input();
        let (sig, pub_key) = sign_ledger_entry_in_v2(&keys_dir, &input).unwrap();
        let entry = LedgerEntry {
            id: 1,
            tx_id: input.tx_id.clone(),
            category: Category::Feature,
            entry_type: EntryType::Implementation,
            entity: input.entity.clone(),
            entity_normalized: input.entity_normalized.clone(),
            change_type: ChangeType::Modify,
            summary: input.summary.clone(),
            reason: input.reason.clone(),
            is_breaking: false,
            committed_at: input.committed_at.clone(),
            verification_status: None,
            verification_basis: None,
            outcome_notes: None,
            origin: input.origin.clone(),
            trace_id: None,
            signature: sig,
            public_key: pub_key.clone(),
            risk: Some(input.risk.clone()),
            related_tickets: Some(input.related_tickets.clone()),
            author: input.author.clone(),
            observed: None,
            prev_hash: None,
            sig_version: 2,
        };
        let pk = pub_key.unwrap();
        assert_eq!(
            classify_entry_signature(&entry, &[], 1),
            SignatureTrustStatus::ValidUnknownKey
        );
        assert_eq!(
            classify_entry_signature(&entry, std::slice::from_ref(&pk), 1),
            SignatureTrustStatus::ValidTrusted
        );
        assert_eq!(
            classify_entry_signature(&entry, &["00".repeat(32)], 1),
            SignatureTrustStatus::ValidUnknownKey
        );
        assert_eq!(
            classify_entry_signature(&entry, &[], 2),
            SignatureTrustStatus::ValidUnknownKey
        );
        // min_sig_version=2 would still accept v2; force reject via version
        let mut v1_entry = entry.clone();
        v1_entry.sig_version = 1;
        assert_eq!(
            classify_entry_signature(&v1_entry, &[], 2),
            SignatureTrustStatus::Invalid
        );
    }

    #[test]
    fn normalize_trusted_public_key_rejects_bad() {
        assert!(normalize_trusted_public_key("").is_err());
        assert!(normalize_trusted_public_key("deadbeef").is_err());
        assert!(normalize_trusted_public_key("-----BEGIN PUBLIC KEY-----").is_err());
        let ok = "a".repeat(64);
        assert_eq!(normalize_trusted_public_key(&ok).unwrap(), ok);
        assert_eq!(
            normalize_trusted_public_key(&"A".repeat(64)).unwrap(),
            "a".repeat(64)
        );
    }

    #[test]
    fn free_text_newlines_sanitized() {
        let mut input = sample_v2_input();
        input.summary = "line1\nline2".into();
        let payload = encode_v2_payload(&input).unwrap();
        assert!(payload.contains("summary:line1 line2"));
        assert_eq!(payload.lines().count(), 14);
    }

    /// Residual columns (not in the v2 basis) may mutate without invalidating
    /// the entry signature — documents the honest residual surface.
    #[test]
    fn residual_columns_mutation_still_valid() {
        let (_temp, keys_dir) = temp_keys_dir();
        let input = sample_v2_input();
        let (sig, pub_key) = sign_ledger_entry_in_v2(&keys_dir, &input).unwrap();
        let sig = sig.unwrap();
        let pub_key = pub_key.unwrap();

        let mut entry = LedgerEntry {
            id: 1,
            tx_id: input.tx_id.clone(),
            category: Category::Feature,
            entry_type: EntryType::Implementation,
            entity: input.entity.clone(),
            entity_normalized: input.entity_normalized.clone(),
            change_type: ChangeType::Modify,
            summary: input.summary.clone(),
            reason: input.reason.clone(),
            is_breaking: false,
            committed_at: input.committed_at.clone(),
            verification_status: None,
            verification_basis: None,
            outcome_notes: None,
            origin: input.origin.clone(),
            trace_id: None,
            signature: Some(sig.clone()),
            public_key: Some(pub_key.clone()),
            risk: Some(input.risk.clone()),
            related_tickets: Some(input.related_tickets.clone()),
            author: input.author.clone(),
            observed: None,
            prev_hash: None,
            sig_version: 2,
        };
        assert!(verify_ledger_entry_signature(&entry));

        // Mutate residual columns only — signature must remain VALID.
        entry.verification_status = Some(crate::types::VerificationStatus::Verified);
        entry.verification_basis = Some(crate::types::VerificationBasis::ManualInspection);
        entry.outcome_notes = Some("mutated notes".into());
        entry.observed = Some(true);
        entry.trace_id = Some("trace-mutated".into());
        entry.id = 999;
        entry.prev_hash = Some("not-in-basis".into());
        assert!(
            verify_ledger_entry_signature(&entry),
            "mutating residual columns must leave the entry signature VALID"
        );
    }

    /// RT-C3: client-supplied signatures must verify against the v2 basis.
    #[test]
    fn supplied_v2_signature_good_accepted_bad_rejected() {
        let (_temp, keys_dir) = temp_keys_dir();
        let input = sample_v2_input();
        let (sig, pub_key) = sign_ledger_entry_in_v2(&keys_dir, &input).unwrap();
        let sig = sig.unwrap();
        let pub_key = pub_key.unwrap();

        assert!(
            verify_entry_signature(&input, &sig, &pub_key),
            "good supplied v2 signature must verify"
        );

        let bad_sig = "00".repeat(64);
        assert!(
            !verify_entry_signature(&input, &bad_sig, &pub_key),
            "bad supplied signature must be rejected"
        );

        // Mutated payload under good sig → reject.
        let mut mutated = input.clone();
        mutated.entity = "src/evil.rs".into();
        mutated.entity_normalized = "src/evil.rs".into();
        assert!(
            !verify_entry_signature(&mutated, &sig, &pub_key),
            "good sig over wrong provenance must be rejected"
        );
    }

    #[test]
    fn from_entry_signs_a_peer_row_as_local() {
        let mut entry = entry_from_v2_pairs(&sample_v2_input(), None, None);
        for (stored, signed) in [
            ("LOCAL", "LOCAL"),
            ("PEER", "LOCAL"),
            ("SIBLING", "SIBLING"),
        ] {
            entry.origin = stored.to_string();
            assert_eq!(LedgerSignInput::from_entry(&entry).origin, signed);
        }
    }

    #[test]
    fn compute_entry_hash_for_entry_fails_loudly_on_encode_error() {
        let mut input = sample_v2_input();
        // BEL is a forbidden control char → encode_v2_payload fails.
        input.summary = "bad\u{0007}summary".into();
        let entry = LedgerEntry {
            id: 1,
            tx_id: input.tx_id.clone(),
            category: Category::Feature,
            entry_type: EntryType::Implementation,
            entity: input.entity.clone(),
            entity_normalized: input.entity_normalized.clone(),
            change_type: ChangeType::Modify,
            summary: input.summary.clone(),
            reason: input.reason.clone(),
            is_breaking: false,
            committed_at: input.committed_at.clone(),
            verification_status: None,
            verification_basis: None,
            outcome_notes: None,
            origin: input.origin.clone(),
            trace_id: None,
            signature: Some("ab".repeat(32)),
            public_key: Some("cd".repeat(32)),
            risk: None,
            related_tickets: None,
            author: input.author.clone(),
            observed: None,
            prev_hash: None,
            sig_version: 2,
        };
        let err = compute_entry_hash_for_entry(&entry).unwrap_err();
        assert!(matches!(err, SignatureVerifyError::ForbiddenControlChar));
    }

    #[test]
    fn classify_incomplete_pairs_are_unsigned() {
        let input = sample_v2_input();
        let sig = Some("ab".repeat(32));
        let pk = Some("cd".repeat(32));

        let sig_only = entry_from_v2_pairs(&input, sig.clone(), None);
        assert_eq!(
            classify_entry_signature(&sig_only, &[], 1),
            SignatureTrustStatus::Unsigned
        );

        let pk_only = entry_from_v2_pairs(&input, None, pk);
        assert_eq!(
            classify_entry_signature(&pk_only, &[], 1),
            SignatureTrustStatus::Unsigned
        );

        let neither = entry_from_v2_pairs(&input, None, None);
        assert_eq!(
            classify_entry_signature(&neither, &[], 1),
            SignatureTrustStatus::Unsigned
        );
    }

    #[test]
    fn trusted_key_error_display_is_locked() {
        assert_eq!(
            normalize_trusted_public_key("").unwrap_err().to_string(),
            "trusted public key is empty"
        );
        assert_eq!(
            normalize_trusted_public_key("-----BEGIN PUBLIC KEY-----")
                .unwrap_err()
                .to_string(),
            "trusted public key must be hex, not PEM"
        );
        assert_eq!(
            normalize_trusted_public_key("deadbeef")
                .unwrap_err()
                .to_string(),
            "trusted public key must be 64 hex chars, got 8"
        );
        let non_hex = format!("g{}", "a".repeat(63));
        assert_eq!(
            normalize_trusted_public_key(&non_hex)
                .unwrap_err()
                .to_string(),
            "trusted public key contains non-hex characters"
        );
    }

    #[test]
    fn signature_verify_error_hex_decode_has_source() {
        let err = verify_payload_bytes(b"payload", "not-hex", "zz").unwrap_err();
        assert!(matches!(
            err,
            SignatureVerifyError::InvalidPublicKeyEncoding(_)
        ));
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn crypto_error_hex_decode_has_source() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("private.key");
        fs::write(&path, "zzzz").unwrap();
        let err = read_private_key(&path).unwrap_err();
        assert!(matches!(err, CryptoError::Hex(_)));
        assert!(std::error::Error::source(&err).is_some());
    }

    // -----------------------------------------------------------------
    // 0625: key-file creation never follows a link, never clobbers, and
    // concurrent first runs converge on one signing identity.
    // -----------------------------------------------------------------

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    /// Upper bound on any wait in the synchronized tests, so an ordering that never happens
    /// fails as an assertion instead of hanging the run.
    const HOOK_TIMEOUT: Duration = Duration::from_secs(30);

    /// Create a file symlink. Without the privilege (Windows) a local run prints
    /// `NOT PROVEN` and the caller returns early; with `CI` set that is a failure instead.
    fn make_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(target, link);
        match made {
            Ok(()) => true,
            Err(e) => {
                assert!(
                    std::env::var_os("CI").is_none(),
                    "CI must be able to create symlinks for the 0625 key tests: {e}"
                );
                eprintln!("NOT PROVEN: could not create a symlink: {e}");
                false
            }
        }
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A one-shot pause: the first writer to reach `stage` for `path` blocks there until
    /// released (or `HOOK_TIMEOUT`); later writers pass straight through.
    struct Pause {
        reached: mpsc::Receiver<()>,
        release: mpsc::Sender<()>,
    }

    fn pause_once_at(path: &Path, stage: KeyWriteStage) -> Pause {
        let (reached_tx, reached) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let fired = AtomicBool::new(false);
        let release_rx = Mutex::new(release_rx);
        key_write_hooks::install(
            path,
            stage,
            Arc::new(move || {
                if fired.swap(true, Ordering::SeqCst) {
                    return;
                }
                let _ = reached_tx.send(());
                let _ = release_rx.lock().unwrap().recv_timeout(HOOK_TIMEOUT);
            }),
        );
        Pause { reached, release }
    }

    type KeyResult = Result<(SigningKey, VerifyingKey), CryptoError>;

    /// Run one caller of the public entry point until it pauses, run a second caller to
    /// completion, then release the first. Returns (first, second).
    fn race_through_entry_point(keys_dir: &Path, pause: Pause) -> (KeyResult, KeyResult) {
        let first = {
            let dir = keys_dir.to_path_buf();
            std::thread::spawn(move || get_or_create_keys_in(&dir))
        };
        pause
            .reached
            .recv_timeout(HOOK_TIMEOUT)
            .expect("first caller must reach the paused key-write stage");
        let second = get_or_create_keys_in(keys_dir);
        let _ = pause.release.send(());
        let first = first.join().expect("first caller thread");
        (first, second)
    }

    /// Both callers succeeded with one signing identity, and the files on disk are that
    /// identity's pair with no temp file left behind.
    fn assert_one_identity(keys_dir: &Path, first: KeyResult, second: KeyResult) {
        let (first_sk, first_vk) = first.expect("first caller must succeed");
        let (second_sk, second_vk) = second.expect("second caller must succeed");
        assert_eq!(
            first_sk.to_bytes(),
            second_sk.to_bytes(),
            "both callers must sign with one identity"
        );
        assert_eq!(first_vk.to_bytes(), second_vk.to_bytes());
        assert_eq!(
            first_vk.to_bytes(),
            first_sk.verifying_key().to_bytes(),
            "returned public key must match the seed"
        );
        let on_disk = read_private_key(&keys_dir.join("private.key")).unwrap();
        assert_eq!(
            on_disk.to_bytes(),
            first_sk.to_bytes(),
            "private.key on disk"
        );
        assert_eq!(
            fs::read_to_string(keys_dir.join("public.pem")).unwrap(),
            hex::encode(first_vk.to_bytes()),
            "public.pem on disk must match the private seed"
        );
        assert_eq!(
            file_names(keys_dir),
            ["private.key", "public.pem"],
            "no stray key or temp files"
        );
    }

    fn write_seed(keys_dir: &Path, seed: [u8; 32]) -> SigningKey {
        fs::write(keys_dir.join("private.key"), hex::encode(seed)).unwrap();
        SigningKey::from_bytes(&seed)
    }

    /// T-4a: a dangling link at `private.key` is refused, not followed.
    #[test]
    fn fresh_install_refuses_a_dangling_private_key_symlink() {
        let (temp, keys_dir) = temp_keys_dir();
        let outside = temp.path().join("outside-private.key");
        if !make_symlink(&outside, &keys_dir.join("private.key")) {
            return;
        }
        let result = get_or_create_keys_in(&keys_dir);
        assert!(
            matches!(result, Err(CryptoError::KeyPathOccupied { .. })),
            "a dangling private.key link must be refused, got {result:?}"
        );
        assert!(!outside.exists(), "the link target must not be created");
        assert_eq!(
            file_names(&keys_dir),
            ["private.key"],
            "nothing else may be written inside the keys dir"
        );
    }

    /// T-4b: a dangling link at `public.pem` is refused when the public key is derived.
    #[test]
    fn missing_public_key_refuses_a_dangling_symlink() {
        let (temp, keys_dir) = temp_keys_dir();
        write_seed(&keys_dir, [7u8; 32]);
        let outside = temp.path().join("outside-public.pem");
        if !make_symlink(&outside, &keys_dir.join("public.pem")) {
            return;
        }
        let result = get_or_create_keys_in(&keys_dir);
        assert!(
            matches!(result, Err(CryptoError::KeyPathOccupied { .. })),
            "a dangling public.pem link must be refused, got {result:?}"
        );
        assert!(!outside.exists(), "the link target must not be created");
    }

    /// T-4c: the mismatch repair replaces a link with a regular file and leaves its target alone.
    #[test]
    fn mismatched_public_key_replaces_a_link_without_writing_through_it() {
        let (_temp, keys_dir) = temp_keys_dir();
        let signing_key = write_seed(&keys_dir, [8u8; 32]);
        let other = SigningKey::from_bytes(&[9u8; 32]).verifying_key();
        let target = keys_dir.join("old-public.pem");
        fs::write(&target, hex::encode(other.to_bytes())).unwrap();
        let link = keys_dir.join("public.pem");
        if !make_symlink(&target, &link) {
            return;
        }
        let (_sk, vk) = get_or_create_keys_in(&keys_dir).unwrap();
        assert_eq!(vk.to_bytes(), signing_key.verifying_key().to_bytes());
        assert!(
            fs::symlink_metadata(&link).unwrap().file_type().is_file(),
            "public.pem must now be a regular file"
        );
        assert_eq!(
            fs::read_to_string(&link).unwrap(),
            hex::encode(vk.to_bytes())
        );
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            hex::encode(other.to_bytes()),
            "the old link target must be byte-unchanged"
        );
    }

    /// T-4d: a secret key file is user-only from creation (no later chmod involved).
    #[cfg(unix)]
    #[test]
    fn key_file_is_created_user_only_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, keys_dir) = temp_keys_dir();
        let path = keys_dir.join("private.key");
        write_new_key_file(&path, b"00", true).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "new private key mode was {mode:o}");
    }

    /// T-4e: key creation never truncates or overwrites an existing file.
    #[test]
    fn key_file_creation_never_clobbers_an_existing_file() {
        let (_temp, keys_dir) = temp_keys_dir();
        let path = keys_dir.join("private.key");
        fs::write(&path, "existing").unwrap();
        let err = write_new_key_file(&path, b"replacement", true)
            .expect_err("creating over an existing file must fail");
        assert!(is_already_exists(&err), "got {err:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "existing");
        assert_eq!(file_names(&keys_dir), ["private.key"], "no temp file left");
    }

    /// T-4g (pin, green on base): a fresh install replaces a stale regular `public.pem`.
    #[test]
    fn fresh_install_replaces_a_stale_public_key_file() {
        let (_temp, keys_dir) = temp_keys_dir();
        let stale = SigningKey::from_bytes(&[5u8; 32]).verifying_key();
        fs::write(keys_dir.join("public.pem"), hex::encode(stale.to_bytes())).unwrap();
        let (sk, vk) = get_or_create_keys_in(&keys_dir).unwrap();
        assert_eq!(vk.to_bytes(), sk.verifying_key().to_bytes());
        assert_eq!(
            fs::read_to_string(keys_dir.join("public.pem")).unwrap(),
            hex::encode(vk.to_bytes())
        );
    }

    /// T-4h (pin, green on base): reads still follow a link to an existing in-root key.
    #[test]
    fn existing_private_key_symlink_inside_root_is_still_read() {
        let (_temp, keys_dir) = temp_keys_dir();
        let seed = [6u8; 32];
        let real = keys_dir.join("real-private.key");
        fs::write(&real, hex::encode(seed)).unwrap();
        if !make_symlink(&real, &keys_dir.join("private.key")) {
            return;
        }
        let (sk, _vk) = get_or_create_keys_in(&keys_dir).unwrap();
        assert_eq!(sk.to_bytes(), seed);
    }

    /// R1: a caller arriving while the first run's private key is not yet complete never
    /// reads partial bytes; both runs end with one identity.
    #[test]
    fn concurrent_first_run_never_reads_a_half_written_private_key() {
        let (_temp, keys_dir) = temp_keys_dir();
        let pause = pause_once_at(&keys_dir.join("private.key"), KeyWriteStage::Staged);
        let (first, second) = race_through_entry_point(&keys_dir, pause);
        assert_one_identity(&keys_dir, first, second);
    }

    /// R2: the run that loses the race to publish `private.key` adopts the winner's key
    /// instead of overwriting it.
    #[test]
    fn concurrent_first_run_loser_adopts_the_winners_private_key() {
        let (_temp, keys_dir) = temp_keys_dir();
        let pause = pause_once_at(&keys_dir.join("private.key"), KeyWriteStage::BeforeCreate);
        let (first, second) = race_through_entry_point(&keys_dir, pause);
        assert_one_identity(&keys_dir, first, second);
    }

    /// R3: two runs deriving a missing `public.pem` never read a half-written one.
    #[test]
    fn concurrent_public_key_publication_is_never_read_half_written() {
        let (_temp, keys_dir) = temp_keys_dir();
        write_seed(&keys_dir, [11u8; 32]);
        let pause = pause_once_at(&keys_dir.join("public.pem"), KeyWriteStage::Staged);
        let (first, second) = race_through_entry_point(&keys_dir, pause);
        assert_one_identity(&keys_dir, first, second);
    }

    /// R4: two runs repairing a mismatched `public.pem` never read a half-written one.
    #[test]
    fn concurrent_public_key_repair_is_never_read_half_written() {
        let (_temp, keys_dir) = temp_keys_dir();
        write_seed(&keys_dir, [12u8; 32]);
        let stale = SigningKey::from_bytes(&[13u8; 32]).verifying_key();
        fs::write(keys_dir.join("public.pem"), hex::encode(stale.to_bytes())).unwrap();
        let pause = pause_once_at(&keys_dir.join("public.pem"), KeyWriteStage::Staged);
        let (first, second) = race_through_entry_point(&keys_dir, pause);
        assert_one_identity(&keys_dir, first, second);
    }

    /// R6: where no-replace publication is unavailable, concurrent first runs fail with
    /// the explicit error and never expose `private.key` under its final name, not even
    /// while one of them holds a fully staged copy; no temp file is left behind.
    #[test]
    fn unavailable_atomic_publication_fails_explicitly_and_never_exposes_the_private_key() {
        let (_temp, keys_dir) = temp_keys_dir();
        let priv_path = keys_dir.join("private.key");
        key_write_hooks::fail_links_to(&priv_path);
        let pause = pause_once_at(&priv_path, KeyWriteStage::Staged);
        let first = {
            let dir = keys_dir.clone();
            std::thread::spawn(move || get_or_create_keys_in(&dir))
        };
        pause
            .reached
            .recv_timeout(HOOK_TIMEOUT)
            .expect("first caller must reach the staged stage");
        let second = get_or_create_keys_in(&keys_dir);
        let visible_while_staged = priv_path.exists();
        let _ = pause.release.send(());
        let first = first.join().expect("first caller thread");
        assert!(
            !visible_while_staged,
            "private.key must not exist under its final name before it is complete"
        );
        for (who, result) in [("first", first), ("second", second)] {
            assert!(
                matches!(result, Err(CryptoError::AtomicPublishUnavailable { .. })),
                "{who} caller must fail explicitly, got {result:?}"
            );
        }
        assert_eq!(
            file_names(&keys_dir),
            Vec::<String>::new(),
            "no key or temp file may be left behind"
        );
    }

    /// R7: a missing `public.pem` that cannot be published atomically is not created in
    /// place; the call fails explicitly and leaves `private.key` untouched.
    #[test]
    fn unavailable_atomic_publication_of_the_public_key_fails_explicitly() {
        let (_temp, keys_dir) = temp_keys_dir();
        write_seed(&keys_dir, [16u8; 32]);
        let before = fs::read(keys_dir.join("private.key")).unwrap();
        key_write_hooks::fail_links_to(&keys_dir.join("public.pem"));
        let result = get_or_create_keys_in(&keys_dir);
        assert!(
            matches!(result, Err(CryptoError::AtomicPublishUnavailable { .. })),
            "must fail explicitly, got {result:?}"
        );
        assert_eq!(fs::read(keys_dir.join("private.key")).unwrap(), before);
        assert_eq!(
            file_names(&keys_dir),
            ["private.key"],
            "no public.pem or temp file may be left behind"
        );
    }

    /// R5 (pin, green on base): a `public.pem` that another writer publishes first is
    /// verified against the seed before it is accepted; a mismatched one is repaired.
    #[test]
    fn public_key_published_by_another_writer_is_verified_before_it_is_accepted() {
        let (_temp, keys_dir) = temp_keys_dir();
        let signing_key = write_seed(&keys_dir, [14u8; 32]);
        let pub_path = keys_dir.join("public.pem");
        let stale_hex = hex::encode(
            SigningKey::from_bytes(&[15u8; 32])
                .verifying_key()
                .to_bytes(),
        );
        let fired = AtomicBool::new(false);
        let injected = pub_path.clone();
        key_write_hooks::install(
            &pub_path,
            KeyWriteStage::BeforeCreate,
            Arc::new(move || {
                if !fired.swap(true, Ordering::SeqCst) {
                    fs::write(&injected, &stale_hex).unwrap();
                }
            }),
        );
        let (sk, vk) = get_or_create_keys_in(&keys_dir).unwrap();
        assert_eq!(sk.to_bytes(), signing_key.to_bytes());
        assert_eq!(vk.to_bytes(), signing_key.verifying_key().to_bytes());
        assert_eq!(
            fs::read_to_string(&pub_path).unwrap(),
            hex::encode(vk.to_bytes()),
            "a mismatched public.pem must not be accepted"
        );
        assert_eq!(file_names(&keys_dir), ["private.key", "public.pem"]);
    }
}
