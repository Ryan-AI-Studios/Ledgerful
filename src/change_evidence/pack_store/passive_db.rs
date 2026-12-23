//! Scoped transport input from the existing-only SQLite lane.
use super::{
    CommitPair, Observation,
    capture_budget::CapturePhase,
    guard_scope,
    paired_checkout::{
        CheckoutInput, CheckoutLimits, CheckoutPairError, CheckoutRequest, observe_paired_checkout,
    },
    qualify_layout,
};
use crate::change_evidence::{
    buffer::MemoryBudget,
    http_worker::WorkerContext,
    inventory::{InventoryError, InventoryLimits},
    opaque::AttestationEvidence,
    scope::ScopeGuard,
    tracked_attributes::TrackedAttributeError,
};
use crate::state::layout::{Layout, StateDirOrigin};
use crate::state::storage::change_evidence::{
    attempts::AttemptHistory,
    http::{BaselineVerdict, CandidatePage, SelectionMetadata},
    writes::prepared::{PreparedGit, PreparedRecheck, PreparedRecord},
};
use gix::ObjectId;
use std::sync::atomic::AtomicUsize;
use uuid::Uuid;

#[cfg(windows)]
use super::capture_db::{
    DB, JOURNAL, SHM, WAL, opened_identity,
    sqlite_open::{
        ArchitectureWalGuard, cold_sqlite_header, open_architecture_input,
        open_architecture_wal_reader, open_immutable_planning_reader,
    },
};
#[cfg(windows)]
use crate::change_evidence::contained::{DatabaseEntryLease, ReadError};
#[cfg(windows)]
use crate::state::storage::change_evidence::EvidenceReader;
#[cfg(any(windows, target_os = "linux"))]
use crate::state::storage::change_evidence::{
    EvidenceStorageError, ExactPreparedKey,
    attempts::attempt_history_in_tx,
    http::{candidates_in_tx, pair_git_key, selection_in_tx},
    resolve_qualified_tx,
    writes::{
        ScopeExpectation, WriteError, WriteScope,
        prepared::{read_prepared_in_tx, recheck_prepared_in_tx},
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PassiveReadError {
    PairNotFound,
    Uninitialized,
    SchemaIncompatible,
    ScopeUnavailable(ScopeCause),
    StorageBusy,
    RequestBudget,
    Internal,
}

/// The check behind a `ScopeUnavailable` answer: a closed set of causes, one per producer
/// site, so a `scope-unavailable` response can name what could not be completed. Codes are
/// keyed by the site, never by forwarding an inner reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(strum::EnumIter))]
#[allow(
    dead_code,
    reason = "each platform constructs a different subset of the variants"
)]
pub(crate) enum ScopeCause {
    /// The route has no state-directory origin.
    OriginUnset,
    /// The scoped passive observation could not be opened.
    OpenScope,
    /// The local Git configuration could not be observed.
    GitConfigObserve,
    /// The pack inventory changed during the read.
    InventoryChanged,
    /// The pack inventory could not be confirmed after the read.
    InventoryConfirm,
    /// The local Git configuration changed during the read.
    GitConfigChanged,
    /// The local Git configuration could not be confirmed after the read.
    GitConfigConfirm,
    /// Evidence storage reported its scope unavailable.
    StorageScope,
    /// Evidence storage was unavailable.
    StorageUnavailable,
    /// A prepared-row write reported its scope unavailable.
    WriteScope,
    /// The absence of a storage entry could not be verified.
    AbsenceUnverified,
    /// The passive scope guard could not be taken.
    PassiveScope,
    /// The scope guard changed across the commit-pair read.
    PairGuardMoved,
    /// The evidence database entry could not be retained.
    DbRetain,
    /// The shared-memory entry could not be retained.
    ShmRetain,
    /// The database could not be retained without writers.
    DbExclusive,
    /// The exclusively retained database identity differs.
    DbIdentity,
    /// The database header could not be read.
    DbHeaderRead,
    /// The database header is not in its cold state.
    DbNotCold,
    /// A sidecar file's state could not be established.
    SidecarState,
    /// The immutable planning reader could not be opened.
    ImmutableOpen,
    /// The opened database identity differs from the retained one.
    OpenedIdentity,
    /// The scope guard changed across the evidence read.
    ReadGuardMoved,
    /// The admitted heap budget is unavailable.
    HeapUnavailable,
    /// The passive storage handle is missing.
    StorageMissing,
    /// The read scope could not be armed.
    ScopeArm,
    /// The admitted heap is missing.
    HeapMissing,
    /// Passive reads are not supported on this target.
    ReadUnsupported,
    /// The isolated reader's guard was unavailable.
    GuardUnavailable,
    /// The isolated reader's pager input was unavailable.
    PagerUnavailable,
    /// The isolated reader found no WAL or shared-memory file.
    CompanionMissing,
    /// The isolated reader found no live SQLite owner of the database.
    NoLiveOwner,
    /// The isolated reader saw its input change during the read.
    ChangedDuringRead,
}

#[allow(
    dead_code,
    reason = "the code is read only by the web route, which is feature-gated"
)]
impl ScopeCause {
    /// A fixed kebab-case code for this cause.
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::OriginUnset => "origin-unset",
            Self::OpenScope => "scope-open",
            Self::GitConfigObserve => "git-config-observe",
            Self::InventoryChanged => "inventory-changed",
            Self::InventoryConfirm => "inventory-confirm",
            Self::GitConfigChanged => "git-config-changed",
            Self::GitConfigConfirm => "git-config-confirm",
            Self::StorageScope => "storage-scope",
            Self::StorageUnavailable => "storage-unavailable",
            Self::WriteScope => "write-scope",
            Self::AbsenceUnverified => "absence-unverified",
            Self::PassiveScope => "scope-guard",
            Self::PairGuardMoved => "pair-guard-moved",
            Self::DbRetain => "db-retain",
            Self::ShmRetain => "shm-retain",
            Self::DbExclusive => "db-exclusive",
            Self::DbIdentity => "db-identity-changed",
            Self::DbHeaderRead => "db-header-read",
            Self::DbNotCold => "db-not-cold",
            Self::SidecarState => "sidecar-state",
            Self::ImmutableOpen => "immutable-open",
            Self::OpenedIdentity => "opened-identity",
            Self::ReadGuardMoved => "read-guard-moved",
            Self::HeapUnavailable => "heap-unavailable",
            Self::StorageMissing => "storage-missing",
            Self::ScopeArm => "scope-arm",
            Self::HeapMissing => "heap-missing",
            Self::ReadUnsupported => "read-unsupported",
            Self::GuardUnavailable => "guard-unavailable",
            Self::PagerUnavailable => "pager-unavailable",
            Self::CompanionMissing => "companion-missing",
            Self::NoLiveOwner => "no-live-owner",
            Self::ChangedDuringRead => "changed-during-read",
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
impl From<EvidenceStorageError> for PassiveReadError {
    fn from(error: EvidenceStorageError) -> Self {
        match error {
            EvidenceStorageError::ForeignScope => Self::PairNotFound,
            EvidenceStorageError::Uninitialized => Self::Uninitialized,
            EvidenceStorageError::SchemaIncompatible => Self::SchemaIncompatible,
            EvidenceStorageError::ScopeUnavailable => {
                Self::ScopeUnavailable(ScopeCause::StorageScope)
            }
            EvidenceStorageError::StorageUnavailable => {
                Self::ScopeUnavailable(ScopeCause::StorageUnavailable)
            }
            EvidenceStorageError::StorageBusy => Self::StorageBusy,
            EvidenceStorageError::PayloadOverBudget => Self::RequestBudget,
            EvidenceStorageError::Corrupt | EvidenceStorageError::InvalidInput => Self::Internal,
        }
    }
}

pub(crate) struct ScopedExactPair {
    guard: ScopeGuard,
    pair: CommitPair,
}

impl ScopedExactPair {
    pub(crate) fn guard(&self) -> &ScopeGuard {
        &self.guard
    }

    pub(crate) fn commits(&self) -> &CommitPair {
        &self.pair
    }
}

pub(crate) struct PassiveSelection<'a> {
    pub(crate) scope: Uuid,
    pub(crate) proof: &'a ScopedExactPair,
    pub(crate) baseline: Option<(&'a str, &'a str)>,
    pub(crate) earlier: Option<&'a PreparedRecord>,
    pub(crate) attestation: &'a AttestationEvidence,
}

/// The three explicit passive-read requests. There is no optional selection and
/// no implicit attestation evidence: only `Full` may run the attestation-backed
/// queries, while `History` reads scoped attempt history for a proven pair.
#[allow(
    dead_code,
    reason = "used by the feature-gated server and platform readers"
)]
pub(crate) enum PassiveRequest<'a> {
    Scope,
    History {
        scope: Uuid,
        proof: &'a ScopedExactPair,
    },
    Full(PassiveSelection<'a>),
}

impl PassiveRequest<'_> {
    #[allow(dead_code, reason = "used by the platform passive readers")]
    fn proof(&self) -> Option<&ScopedExactPair> {
        match self {
            Self::Scope => None,
            Self::History { proof, .. } => Some(proof),
            Self::Full(selected) => Some(selected.proof),
        }
    }
}

pub(crate) struct PassiveRead {
    pub(crate) scope: Uuid,
    pub(crate) history: Option<Result<AttemptHistory, PassiveReadError>>,
    pub(crate) candidates: Option<Result<CandidatePage, PassiveReadError>>,
    pub(crate) selection: Option<Result<SelectionMetadata, PassiveReadError>>,
    pub(crate) prepared: Result<Option<PreparedRecord>, PassiveReadError>,
    pub(crate) pair_git: Result<Option<PreparedGit>, PassiveReadError>,
    pub(crate) prepared_recheck: Option<Result<PreparedRecheck, PassiveReadError>>,
}

#[cfg(any(windows, target_os = "linux"))]
fn prepared_error(error: WriteError) -> PassiveReadError {
    match error {
        WriteError::Storage(error) => error.into(),
        WriteError::ScopeUnavailable => PassiveReadError::ScopeUnavailable(ScopeCause::WriteScope),
        WriteError::PayloadOverBudget => PassiveReadError::RequestBudget,
        _ => PassiveReadError::Internal,
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn record_forbidden_query(query: ForbiddenQuery) {
    #[cfg(all(test, any(windows, target_os = "linux")))]
    forbidden_query_probe::record(query);
    #[cfg(not(all(test, any(windows, target_os = "linux"))))]
    let _ = query;
}

#[cfg(any(windows, target_os = "linux"))]
#[derive(Clone, Copy)]
enum ForbiddenQuery {
    Candidates,
    Selection,
    Prepared,
    PairGit,
    Recheck,
}

#[cfg(any(windows, target_os = "linux"))]
fn read_passive_snapshot(
    connection: &rusqlite::Connection,
    guard: &ScopeGuard,
    request: PassiveRequest<'_>,
) -> Result<PassiveRead, EvidenceStorageError> {
    #[cfg(all(test, any(windows, target_os = "linux")))]
    snapshot_probe::record();
    let tx = connection
        .unchecked_transaction()
        .map_err(crate::state::storage::change_evidence::sql_error)?;
    let scope = resolve_qualified_tx(&tx, guard.as_bytes())?;
    let mut read = PassiveRead {
        scope,
        history: None,
        candidates: None,
        selection: None,
        prepared: Ok(None),
        pair_git: Ok(None),
        prepared_recheck: None,
    };
    match request {
        PassiveRequest::Scope => {}
        PassiveRequest::History {
            scope: requested_scope,
            proof,
        } => {
            if requested_scope != scope {
                return Err(EvidenceStorageError::ForeignScope);
            }
            read.history = Some(
                attempt_history_in_tx(&tx, guard.as_bytes(), scope, proof.commits())
                    .map_err(PassiveReadError::from),
            );
            // No attestation-backed query runs on this path. Keep the Git section
            // unavailable rather than claiming that no prepared row exists.
            read.pair_git = Err(PassiveReadError::Internal);
        }
        PassiveRequest::Full(selected) => {
            if selected.scope != scope {
                return Err(EvidenceStorageError::ForeignScope);
            }
            let proof = selected.proof.commits();
            let head = proof.head.to_string();
            let base = proof.parent.to_string();
            let ownership = WriteScope {
                guard: guard.as_bytes(),
                expected: ScopeExpectation::Existing(scope),
            };
            let key = selected
                .baseline
                .map(|(name, digest)| ExactPreparedKey::new(&head, &base, name, digest))
                .transpose()?;
            if let Some(earlier) = selected.earlier {
                let key = key.as_ref().ok_or(EvidenceStorageError::InvalidInput)?;
                record_forbidden_query(ForbiddenQuery::Recheck);
                read.prepared_recheck = Some(
                    recheck_prepared_in_tx(&tx, ownership, key, earlier).map_err(prepared_error),
                );
            } else {
                read.history = Some(
                    attempt_history_in_tx(&tx, guard.as_bytes(), scope, proof)
                        .map_err(PassiveReadError::from),
                );
                if let Some(key) = &key {
                    record_forbidden_query(ForbiddenQuery::Selection);
                    read.selection = Some(
                        selection_in_tx(&tx, guard.as_bytes(), scope, key, selected.attestation)
                            .map_err(PassiveReadError::from),
                    );
                    record_forbidden_query(ForbiddenQuery::Prepared);
                    read.prepared =
                        read_prepared_in_tx(&tx, ownership, key).map_err(prepared_error);
                    if let Ok(Some(record)) = &read.prepared
                        && record.captured_at.is_some()
                    {
                        record_forbidden_query(ForbiddenQuery::Recheck);
                        read.prepared_recheck = Some(
                            recheck_prepared_in_tx(&tx, ownership, key, record)
                                .map_err(prepared_error),
                        );
                    }
                }
                if !matches!(&read.prepared, Ok(Some(_))) {
                    read.pair_git = (|| {
                        record_forbidden_query(ForbiddenQuery::PairGit);
                        let Some((name, digest)) = pair_git_key(&tx, scope, &head, &base)
                            .map_err(PassiveReadError::from)?
                        else {
                            return Ok(None);
                        };
                        let key = ExactPreparedKey::new(&head, &base, &name, &digest)
                            .map_err(PassiveReadError::from)?;
                        read_prepared_in_tx(&tx, ownership, &key)
                            .map(|row| row.map(|row| row.evidence.git))
                            .map_err(prepared_error)
                    })();
                }
                record_forbidden_query(ForbiddenQuery::Candidates);
                read.candidates = Some(
                    candidates_in_tx(
                        &tx,
                        guard.as_bytes(),
                        scope,
                        &head,
                        &base,
                        selected.attestation,
                    )
                    .map_err(PassiveReadError::from),
                );
            }
        }
    }
    tx.commit()
        .map_err(crate::state::storage::change_evidence::sql_error)?;
    Ok(read)
}

#[cfg(windows)]
fn require_absent(observation: &Observation<'_>, paths: &[&str]) -> Result<(), PassiveReadError> {
    entries_absent(&observation.root, &observation.io, paths)
        .then_some(())
        .ok_or(PassiveReadError::ScopeUnavailable(
            ScopeCause::AbsenceUnverified,
        ))
}

#[cfg(windows)]
fn entries_absent(
    root: &crate::change_evidence::contained::ContainedRoot,
    io: &crate::change_evidence::contained::ReadBudget<'_>,
    paths: &[&str],
) -> bool {
    paths.iter().all(|path| {
        matches!(
            root.observe_database_entry(path, io),
            Err(ReadError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
        )
    })
}

#[cfg(windows)]
const ARCH_MAIN: &str = "ledger.db";
#[cfg(windows)]
const ARCH_WAL: &str = "ledger.db-wal";
#[cfg(windows)]
const ARCH_SHM: &str = "ledger.db-shm";
#[cfg(windows)]
const ARCH_JOURNAL: &str = "ledger.db-journal";

#[cfg(windows)]
enum ArchitectureLease {
    Cold {
        _exclusive: DatabaseEntryLease,
    },
    Live {
        wal: DatabaseEntryLease,
        shm: DatabaseEntryLease,
        main_file: std::fs::File,
        wal_file: std::fs::File,
        guard: ArchitectureWalGuard,
        epoch: [blake3::Hash; 3],
    },
    Quiet {
        exclusive: DatabaseEntryLease,
        wal: DatabaseEntryLease,
        shm: DatabaseEntryLease,
        shm_len: u64,
        certificate: [u8; QUIET_CERTIFICATE],
        header: [u8; 100],
        main_len: u64,
    },
}

#[cfg(windows)]
const ARCH_MAX_DATABASE: u64 = 64 * 1024 * 1024;
#[cfg(windows)]
const ARCH_MAX_WAL: u64 = 4 * 1024 * 1024;
#[cfg(windows)]
const ARCH_SHM_PAGE: u64 = 32 * 1024;
#[cfg(windows)]
pub(super) const QUIET_CERTIFICATE: usize = 136;

#[cfg(windows)]
fn read_exact_at(file: &std::fs::File, mut output: &mut [u8], mut offset: u64) -> Option<()> {
    use std::os::windows::fs::FileExt;
    while !output.is_empty() {
        let bytes = file.seek_read(output, offset).ok()?;
        if bytes == 0 {
            return None;
        }
        output = output.get_mut(bytes..)?;
        offset += bytes as u64;
    }
    Some(())
}

#[cfg(windows)]
fn architecture_epoch(
    main: &std::fs::File,
    wal: &std::fs::File,
    guard: &ArchitectureWalGuard,
    io: &crate::change_evidence::contained::ReadBudget<'_>,
) -> Option<[blake3::Hash; 3]> {
    use super::published_snapshot::{SnapshotValidator, WAL_HEADER};

    let main_len = main.metadata().ok()?.len();
    let wal_len = wal.metadata().ok()?.len();
    let shm_len = guard.shm().metadata().ok()?.len();
    let mut header = [0; 100];
    read_exact_at(main, &mut header, 0)?;
    if main_len > ARCH_MAX_DATABASE
        || header[18..20] != [2, 2]
        || !cold_sqlite_header(&header, main_len)
        || !(WAL_HEADER as u64 + 1..=ARCH_MAX_WAL).contains(&wal_len)
        || !(ARCH_SHM_PAGE..=16 * ARCH_SHM_PAGE).contains(&shm_len)
        || !shm_len.is_multiple_of(ARCH_SHM_PAGE)
    {
        return None;
    }
    let encoded = u16::from_be_bytes([header[16], header[17]]);
    let page_size = if encoded == 1 {
        65_536
    } else {
        u32::from(encoded)
    };
    let mut wal_header = [0; WAL_HEADER];
    let mut index = vec![0; usize::try_from(shm_len).ok()?];
    read_exact_at(wal, &mut wal_header, 0)?;
    read_exact_at(guard.shm(), &mut index, 0)?;
    // An unbackfilled WAL always requires SQLite to consult its page index.
    // Partial checkpoints need separate evidence linking MAIN to those frames.
    if index[96..100] != [0; 4] {
        return None;
    }
    let mut validator = SnapshotValidator::begin(
        &index,
        &wal_header,
        wal_len,
        page_size,
        ARCH_MAX_WAL,
        ARCH_MAX_DATABASE,
    )
    .ok()?;
    let plan = validator.read_plan();
    let mut frame = vec![0; plan.frame_bytes];
    let mut frame_pages = Vec::with_capacity(plan.frames as usize);
    let mut wal_hash = blake3::Hasher::new();
    wal_hash.update(&wal_header);
    let mut offset = WAL_HEADER as u64;
    for _ in 0..plan.frames {
        io.checkpoint().ok()?;
        read_exact_at(wal, &mut frame, offset)?;
        validator.push_frame(&frame).ok()?;
        frame_pages.push(u32::from_be_bytes(frame.get(..4)?.try_into().ok()?));
        wal_hash.update(&frame);
        offset += frame.len() as u64;
    }
    let committed = validator.finish().ok()?;
    if committed.wal_bytes() != wal_len
        || wal.metadata().ok()?.len() != wal_len
        || guard.shm().metadata().ok()?.len() != shm_len
        || !architecture_wal_index_matches(&index, &frame_pages)
    {
        return None;
    }
    Some([
        architecture_file_hash(main, main_len, io)?,
        wal_hash.finalize(),
        blake3::hash(&index),
    ])
}

/// Check the active 3.54.1 native-endian page-number and hash arrays used by
/// walFindFrame. A valid WAL prefix alone cannot attest a shared lookup table.
#[cfg(windows)]
fn architecture_wal_index_matches(index: &[u8], mut frames: &[u32]) -> bool {
    const HEADER_BYTES: usize = 136;
    const TABLE_BYTES: usize = 16 * 1024;
    const HASH_SLOTS: usize = TABLE_BYTES / 2;
    const PAGE_NUMBERS: usize = TABLE_BYTES / 4;
    const HASH_MULTIPLIER: u32 = 383;

    for (block, bytes) in index
        .as_chunks::<{ 2 * TABLE_BYTES }>()
        .0
        .iter()
        .enumerate()
    {
        let offsets = if block == 0 { HEADER_BYTES } else { 0 };
        let (pages, remaining) = frames.split_at(frames.len().min(PAGE_NUMBERS - offsets / 4));
        let mut slots = [0u16; HASH_SLOTS];
        for (frame, (&page_number, recorded)) in pages
            .iter()
            .zip(bytes[offsets..TABLE_BYTES].as_chunks::<4>().0)
            .enumerate()
        {
            if *recorded != page_number.to_ne_bytes() {
                return false;
            }
            let mut slot = (page_number.wrapping_mul(HASH_MULTIPLIER) as usize) & (HASH_SLOTS - 1);
            while slots[slot] != 0 {
                slot = (slot + 1) & (HASH_SLOTS - 1);
            }
            slots[slot] = (frame + 1) as u16;
        }
        if !bytes[TABLE_BYTES..]
            .as_chunks::<2>()
            .0
            .iter()
            .zip(slots)
            .all(|(recorded, expected)| *recorded == expected.to_ne_bytes())
        {
            return false;
        }
        if remaining.is_empty() {
            return true;
        }
        frames = remaining;
    }
    false
}

#[cfg(windows)]
fn architecture_file_hash(
    file: &std::fs::File,
    len: u64,
    io: &crate::change_evidence::contained::ReadBudget<'_>,
) -> Option<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0; 16 * 1024];
    let mut at = 0;
    while at < len {
        io.checkpoint().ok()?;
        let bytes = (len - at).min(buffer.len() as u64) as usize;
        read_exact_at(file, &mut buffer[..bytes], at)?;
        hasher.update(&buffer[..bytes]);
        at += bytes as u64;
    }
    (file.metadata().ok()?.len() == len).then(|| hasher.finalize())
}

#[cfg(windows)]
fn quiet_empty_pair(
    root: &crate::change_evidence::contained::ContainedRoot,
    io: &crate::change_evidence::contained::ReadBudget<'_>,
    main: crate::change_evidence::contained::Identity,
    original_wal: DatabaseEntryLease,
) -> Option<ArchitectureLease> {
    // MAIN first: a client that holds MAIN open for writing makes this fail before
    // any companion is locked, so a client that is mid-open is not starved.
    let exclusive = root
        .retain_database_read_excluding_writers(ARCH_MAIN, io)
        .ok()?;
    if exclusive.identity() != main {
        return None;
    }
    let wal = root
        .retain_database_read_excluding_writers(ARCH_WAL, io)
        .ok()?;
    if wal.identity() != original_wal.identity() {
        return None;
    }
    drop(original_wal); // kept until the excluding lease is held and compared
    let shm = root
        .retain_database_read_excluding_writers(ARCH_SHM, io)
        .ok()?;
    // All certification happens with the three excluding leases held.
    if !entries_absent(root, io, &[ARCH_JOURNAL]) || wal.file_len(io).ok()? != 0 {
        return None;
    }
    let shm_len = shm.file_len(io).ok()?;
    if !(ARCH_SHM_PAGE..=16 * ARCH_SHM_PAGE).contains(&shm_len)
        || !shm_len.is_multiple_of(ARCH_SHM_PAGE)
    {
        return None;
    }
    let certificate = shm.read_prefix::<QUIET_CERTIFICATE>(io).ok()?;
    let (header, main_len) = exclusive.database_header(io).ok()?;
    if main_len > ARCH_MAX_DATABASE
        || !cold_sqlite_header(&header, main_len)
        || header[18..20] != [2, 2]
    {
        return None;
    }
    let encoded = u16::from_be_bytes([header[16], header[17]]);
    let page_size = if encoded == 1 {
        65_536
    } else {
        u32::from(encoded)
    };
    super::published_snapshot::verify_empty(
        &certificate,
        &header,
        main_len,
        0,
        page_size,
        ARCH_MAX_DATABASE,
    )
    .ok()?;
    // Zero backfill and zero attempted backfill (SQLite: mxFrame >= nBackfillAttempted).
    if certificate[96..100] != [0; 4] || certificate[128..132] != [0; 4] {
        return None;
    }
    Some(ArchitectureLease::Quiet {
        exclusive,
        wal,
        shm,
        shm_len,
        certificate,
        header,
        main_len,
    })
}

#[cfg(windows)]
fn memory_temp_store(connection: &rusqlite::Connection) -> bool {
    connection
        .pragma_update(None, "temp_store", "MEMORY")
        .is_ok()
        && connection
            .pragma_query_value(None, "temp_store", |row| row.get::<_, i64>(0))
            .ok()
            == Some(2)
}

/// Win32 reader custody is limited to this callback and its checked close.
/// Open from the resolved state directory, which can differ from the checkout.
#[cfg(windows)]
pub(super) fn read_architecture<T>(
    layout: &Layout,
    verified_binary_startup: bool,
    inspect: impl FnOnce(rusqlite::Connection, std::time::Instant) -> (rusqlite::Connection, T),
) -> Option<T> {
    use super::capture_budget::CaptureBudget;
    let budget = CaptureBudget::new();
    read_architecture_in_phase(layout, verified_binary_startup, budget.phase()?, inspect)
}

#[cfg(all(windows, test))]
pub(super) fn read_architecture_for_native_test<T>(
    layout: &Layout,
    duration: std::time::Duration,
    inspect: impl FnOnce(rusqlite::Connection, std::time::Instant) -> (rusqlite::Connection, T),
) -> Option<T> {
    let budget = super::capture_budget::CaptureBudget::new();
    let mut phase = budget.phase()?;
    phase.deadline = std::time::Instant::now().checked_add(duration)?;
    read_architecture_in_phase(layout, true, phase, inspect)
}

#[cfg(windows)]
pub(super) fn read_architecture_in_phase<T>(
    layout: &Layout,
    verified_binary_startup: bool,
    phase: super::capture_budget::CapturePhase<'_>,
    inspect: impl FnOnce(rusqlite::Connection, std::time::Instant) -> (rusqlite::Connection, T),
) -> Option<T> {
    use crate::change_evidence::contained::{ContainedRoot, ReadBudget};

    let io = ReadBudget::new_shared(
        phase.remaining_read_bytes(),
        phase.deadline,
        phase.interrupted,
        phase.aggregate,
    );
    let checkout_path = layout.root.as_std_path();
    let checkout = ContainedRoot::open(checkout_path, &io).ok()?;
    let state = layout.state_subdir();
    let root = ContainedRoot::open(state.as_std_path(), &io).ok()?;
    let main = root.retain_database_entry(ARCH_MAIN, &io).ok()?;
    if !entries_absent(&root, &io, &[ARCH_JOURNAL]) {
        return None;
    }
    let lease = match root.retain_database_entry(ARCH_WAL, &io) {
        Ok(wal) if wal.file_len(&io).ok()? == 0 => {
            quiet_empty_pair(&root, &io, main.identity(), wal)?
        }
        Ok(wal) if verified_binary_startup => {
            let shm = root.retain_database_entry(ARCH_SHM, &io).ok()?;
            let guard = ArchitectureWalGuard::acquire(open_architecture_input(
                state.join(ARCH_SHM).as_std_path(),
                shm.identity(),
            )?)?;
            let main_file =
                open_architecture_input(state.join(ARCH_MAIN).as_std_path(), main.identity())?;
            let wal_file =
                open_architecture_input(state.join(ARCH_WAL).as_std_path(), wal.identity())?;
            let epoch = architecture_epoch(&main_file, &wal_file, &guard, &io)?;
            ArchitectureLease::Live {
                wal,
                shm,
                main_file,
                wal_file,
                guard,
                epoch,
            }
        }
        Err(ReadError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            let exclusive = root
                .retain_database_read_excluding_writers(ARCH_MAIN, &io)
                .ok()?;
            if main.identity() != exclusive.identity()
                || !entries_absent(&root, &io, &[ARCH_WAL, ARCH_SHM, ARCH_JOURNAL])
            {
                return None;
            }
            let (header, bytes) = exclusive.database_header(&io).ok()?;
            if !cold_sqlite_header(&header, bytes) {
                return None;
            }
            ArchitectureLease::Cold {
                _exclusive: exclusive,
            }
        }
        _ => return None,
    };
    let path = state.join(ARCH_MAIN);
    let reader = match &lease {
        ArchitectureLease::Cold { .. } | ArchitectureLease::Quiet { .. } => {
            open_immutable_planning_reader(path.as_std_path())
        }
        ArchitectureLease::Live { .. } => open_architecture_wal_reader(path.as_std_path()),
    }
    .ok()?;
    if opened_identity(&reader).ok() != Some(main.identity()) {
        reader.close().ok()?;
        return None;
    }
    if matches!(lease, ArchitectureLease::Quiet { .. }) && !memory_temp_store(&reader) {
        reader.close().ok()?;
        return None;
    }
    let (reader, observed) = inspect(reader, phase.deadline);
    let opened_matches = opened_identity(&reader).ok() == Some(main.identity());
    reader.close().ok()?;
    let state_matches = ContainedRoot::open(state.as_std_path(), &io)
        .ok()?
        .identity()
        == root.identity();
    let checkout_matches =
        ContainedRoot::open(checkout_path, &io).ok()?.identity() == checkout.identity();
    let main_matches = root.observe_database_entry(ARCH_MAIN, &io).ok()? == main.identity();
    let layout_matches = match lease {
        ArchitectureLease::Cold { .. } => {
            entries_absent(&root, &io, &[ARCH_WAL, ARCH_SHM, ARCH_JOURNAL])
        }
        ArchitectureLease::Live {
            wal,
            shm,
            main_file,
            wal_file,
            guard,
            epoch,
        } => {
            let still_matches = root.observe_database_entry(ARCH_WAL, &io).ok()? == wal.identity()
                && root.observe_database_entry(ARCH_SHM, &io).ok()? == shm.identity()
                && entries_absent(&root, &io, &[ARCH_JOURNAL])
                && architecture_epoch(&main_file, &wal_file, &guard, &io)? == epoch;
            guard.release() && still_matches
        }
        ArchitectureLease::Quiet {
            exclusive,
            wal,
            shm,
            shm_len,
            certificate,
            header,
            main_len,
        } => {
            root.observe_database_entry(ARCH_WAL, &io).ok()? == wal.identity()
                && root.observe_database_entry(ARCH_SHM, &io).ok()? == shm.identity()
                && entries_absent(&root, &io, &[ARCH_JOURNAL])
                && wal.file_len(&io).ok()? == 0
                && shm.file_len(&io).ok()? == shm_len
                && shm.read_prefix::<QUIET_CERTIFICATE>(&io).ok()? == certificate
                && exclusive.database_header(&io).ok()? == (header, main_len)
        }
    };
    (opened_matches && state_matches && checkout_matches && main_matches && layout_matches)
        .then_some(observed)
}

#[cfg(windows)]
enum SidecarLease {
    Live {
        _wal: DatabaseEntryLease,
        _shm: DatabaseEntryLease,
    },
    Cold {
        _exclusive: DatabaseEntryLease,
    },
}

impl Observation<'_> {
    fn passive_scope(
        &mut self,
        layout: &Layout,
        origin: StateDirOrigin,
    ) -> Result<ScopeGuard, PassiveReadError> {
        let check = || {
            self.io
                .checkpoint()
                .map_err(|_| PassiveReadError::RequestBudget)
        };
        check()?;
        let result = (|| {
            qualify_layout(layout, origin, &mut self.work)?;
            self.root
                .confirm_reacquired(layout.root.as_std_path(), &self.io, &mut self.work)?;
            guard_scope(&self.root, &mut self.work)
        })();
        self.io
            .checkpoint()
            .map_err(|_| PassiveReadError::RequestBudget)?;
        result.map_err(|_| PassiveReadError::ScopeUnavailable(ScopeCause::PassiveScope))
    }

    /// This seals the historical pair to the same admitted repository as its Git
    /// object proof. It does not require the requested commit to be current HEAD.
    pub(crate) fn observe_scoped_commit_pair(
        &mut self,
        layout: &Layout,
        origin: StateDirOrigin,
        head: ObjectId,
        parent: ObjectId,
    ) -> Result<ScopedExactPair, PassiveReadError> {
        let guard = self.passive_scope(layout, origin)?;
        let pair = self.observe_commit_pair(head, parent);
        if self.passive_scope(layout, origin)? != guard {
            return Err(PassiveReadError::ScopeUnavailable(
                ScopeCause::PairGuardMoved,
            ));
        }
        let pair = pair.map_err(|reason| match reason {
            "deadline" | "work-cap" | "memory-cap" | "pack-read-cap" | "inventory-entry-cap" => {
                PassiveReadError::RequestBudget
            }
            _ => PassiveReadError::PairNotFound,
        })?;
        Ok(ScopedExactPair { guard, pair })
    }

    /// With no selection, read capability only. With a selection, verify the
    /// scoped identity inside the same snapshot as the bounded attempt history.
    #[cfg(windows)]
    pub(crate) fn read_passive_evidence(
        &mut self,
        layout: &Layout,
        origin: StateDirOrigin,
        worker: &WorkerContext,
        request: PassiveRequest<'_>,
    ) -> Result<PassiveRead, PassiveReadError> {
        let guard = self.passive_scope(layout, origin)?;
        if request.proof().is_some_and(|proof| proof.guard != guard) {
            return Err(PassiveReadError::PairNotFound);
        }
        // A read-only SQLite main connection may still create WAL companions.
        // Retain *both* already existing files without delete sharing until SQLite
        // closes. Admission refuses a missing or redirected companion before SQL.
        let main = self
            .root
            .retain_database_entry(DB, &self.io)
            .map_err(|error| match error {
                ReadError::Io(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    PassiveReadError::Uninitialized
                }
                _ => PassiveReadError::ScopeUnavailable(ScopeCause::DbRetain),
            })?;
        let path = layout.state_subdir().join("ledger.db");
        let lease = match self.root.retain_database_entry(WAL, &self.io) {
            Ok(wal) => {
                let shm = self
                    .root
                    .retain_database_entry(SHM, &self.io)
                    .map_err(|_| PassiveReadError::ScopeUnavailable(ScopeCause::ShmRetain))?;
                require_absent(self, &[JOURNAL])?;
                SidecarLease::Live {
                    _wal: wal,
                    _shm: shm,
                }
            }
            Err(ReadError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                let exclusive = self
                    .root
                    .retain_database_read_excluding_writers(DB, &self.io)
                    .map_err(|_| PassiveReadError::ScopeUnavailable(ScopeCause::DbExclusive))?;
                if exclusive.identity() != main.identity() {
                    return Err(PassiveReadError::ScopeUnavailable(ScopeCause::DbIdentity));
                }
                require_absent(self, &[WAL, SHM, JOURNAL])?;
                let (header, bytes) = exclusive
                    .database_header(&self.io)
                    .map_err(|_| PassiveReadError::ScopeUnavailable(ScopeCause::DbHeaderRead))?;
                if !cold_sqlite_header(&header, bytes) {
                    return Err(PassiveReadError::ScopeUnavailable(ScopeCause::DbNotCold));
                }
                SidecarLease::Cold {
                    _exclusive: exclusive,
                }
            }
            _ => return Err(PassiveReadError::ScopeUnavailable(ScopeCause::SidecarState)),
        };
        let mut reader = match lease {
            SidecarLease::Live { .. } => EvidenceReader::open_existing(path.as_std_path())?,
            SidecarLease::Cold { .. } => EvidenceReader::from_immutable_connection(
                open_immutable_planning_reader(path.as_std_path())
                    .map_err(|_| PassiveReadError::ScopeUnavailable(ScopeCause::ImmutableOpen))?,
            )?,
        };
        let connection = reader.connection_mut();
        if opened_identity(connection).ok() != Some(main.identity()) {
            return Err(PassiveReadError::ScopeUnavailable(
                ScopeCause::OpenedIdentity,
            ));
        }
        let registered = worker.register(connection).map_err(|error| match error {
            crate::change_evidence::http_worker::WorkerError::Cancelled => {
                PassiveReadError::RequestBudget
            }
            _ => PassiveReadError::Internal,
        })?;
        let result = read_passive_snapshot(registered.connection(), &guard, request);
        drop(registered);
        drop(reader);
        if matches!(lease, SidecarLease::Cold { .. }) {
            require_absent(self, &[WAL, SHM, JOURNAL])?;
        }
        if self.passive_scope(layout, origin)? != guard {
            return Err(PassiveReadError::ScopeUnavailable(
                ScopeCause::ReadGuardMoved,
            ));
        }
        result.map_err(PassiveReadError::from)
    }

    #[cfg(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu",
        feature = "web"
    ))]
    pub(crate) fn read_passive_evidence(
        &mut self,
        layout: &Layout,
        origin: StateDirOrigin,
        worker: &WorkerContext,
        request: PassiveRequest<'_>,
    ) -> Result<PassiveRead, PassiveReadError> {
        use super::isolated_passive::{SNAPSHOTS_PER_REQUEST, observe};
        use super::linux_capture::LinuxReadScope;
        let bytes = crate::change_evidence::passive_startup::admitted_heap_bytes().ok_or(
            PassiveReadError::ScopeUnavailable(ScopeCause::HeapUnavailable),
        )?;
        let guard = self.passive_scope(layout, origin)?;
        if request.proof().is_some_and(|proof| proof.guard != guard) {
            return Err(PassiveReadError::PairNotFound);
        }
        let storage = self
            .passive_storage
            .as_mut()
            .ok_or(PassiveReadError::ScopeUnavailable(
                ScopeCause::StorageMissing,
            ))?;
        // Allocation work is cumulative across the two snapshots. Live
        // allocation stays bounded by one slice and the shared memory budget.
        let request_credit = bytes
            .checked_mul(SNAPSHOTS_PER_REQUEST)
            .ok_or(PassiveReadError::RequestBudget)?;
        let remaining = storage.heap_credit.unwrap_or(request_credit);
        let slice = bytes.min(remaining);
        let fresh_heap = storage.heap.is_none();
        if fresh_heap {
            if slice == 0 {
                return Err(PassiveReadError::RequestBudget);
            }
            storage.heap = Some(
                storage
                    .work
                    .reserve_native_heap(slice)
                    .map_err(|_| PassiveReadError::RequestBudget)?,
            );
        }
        let (root, proc_fd) = self.root.linux_capture_anchors();
        let scope =
            LinuxReadScope::arm(root, proc_fd, &mut storage.work, &self.io).map_err(|reason| {
                match reason {
                    "deadline" | "work-cap" | "memory-cap" => PassiveReadError::RequestBudget,
                    _ => PassiveReadError::ScopeUnavailable(ScopeCause::ScopeArm),
                }
            })?;
        let result = observe(
            &scope,
            &self.io,
            &mut storage.work,
            storage
                .heap
                .as_ref()
                .ok_or(PassiveReadError::ScopeUnavailable(ScopeCause::HeapMissing))?,
            worker,
            |connection| {
                read_passive_snapshot(connection, &guard, request).map_err(PassiveReadError::from)
            },
        )?;
        // Success includes checked close and helper join. A ticket held
        // after any earlier failure retains its original lifetime.
        if fresh_heap && let Some(heap) = storage.heap.take() {
            let spent = slice - heap.remaining_credit();
            storage.heap_credit = Some(remaining - spent);
        }
        if self.passive_scope(layout, origin)? != guard {
            return Err(PassiveReadError::ScopeUnavailable(
                ScopeCause::ReadGuardMoved,
            ));
        }
        Ok(result)
    }

    #[cfg(not(any(
        windows,
        all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu",
            feature = "web"
        )
    )))]
    pub(crate) fn read_passive_evidence(
        &mut self,
        _: &Layout,
        _: StateDirOrigin,
        _: &WorkerContext,
        _: PassiveRequest<'_>,
    ) -> Result<PassiveRead, PassiveReadError> {
        Err(PassiveReadError::ScopeUnavailable(
            ScopeCause::ReadUnsupported,
        ))
    }
}

fn checkout_verdict(error: CheckoutPairError) -> BaselineVerdict {
    match error {
        CheckoutPairError::Changed(CheckoutInput::Refs)
        | CheckoutPairError::Input(CheckoutInput::Revision, "head-mismatch") => {
            BaselineVerdict::HeadMoved
        }
        CheckoutPairError::VisibleUntracked
        | CheckoutPairError::Inventory(InventoryError::TrackedNamespace)
        | CheckoutPairError::Tracked(TrackedAttributeError::Tracked("worktree-blob-mismatch")) => {
            BaselineVerdict::DirtyWorktree
        }
        _ => BaselineVerdict::LiveProofUnavailable,
    }
}

pub(crate) fn prove_live_checkout(
    layout: &Layout,
    origin: StateDirOrigin,
    worker: &WorkerContext,
    memory: &MemoryBudget,
    read_bytes: &AtomicUsize,
    pair: &ScopedExactPair,
) -> Result<(), BaselineVerdict> {
    let checkout = observe_paired_checkout(
        CheckoutRequest {
            layout,
            origin,
            head: pair.commits().head,
            parent: pair.commits().parent,
        },
        CheckoutLimits {
            inventory: InventoryLimits {
                entries: 4096,
                directories: 4097,
            },
            read_bytes: 64 * 1024 * 1024,
            work_units: 2_000_000,
        },
        CapturePhase {
            deadline: worker.deadline(),
            interrupted: worker.interrupted(),
            aggregate: read_bytes,
            memory,
        },
    )
    .map_err(checkout_verdict)?;
    if checkout.guard() == pair.guard() && checkout.commits() == pair.commits() {
        Ok(())
    } else {
        Err(BaselineVerdict::LiveProofUnavailable)
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod forbidden_query_probe {
    use super::{ForbiddenQuery, ForbiddenQueryCounts};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CANDIDATES: AtomicUsize = AtomicUsize::new(0);
    static SELECTION: AtomicUsize = AtomicUsize::new(0);
    static PREPARED: AtomicUsize = AtomicUsize::new(0);
    static PAIR_GIT: AtomicUsize = AtomicUsize::new(0);
    static RECHECK: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn record(query: ForbiddenQuery) {
        match query {
            ForbiddenQuery::Candidates => {
                CANDIDATES.fetch_add(1, Ordering::Relaxed);
            }
            ForbiddenQuery::Selection => {
                SELECTION.fetch_add(1, Ordering::Relaxed);
            }
            ForbiddenQuery::Prepared => {
                PREPARED.fetch_add(1, Ordering::Relaxed);
            }
            ForbiddenQuery::PairGit => {
                PAIR_GIT.fetch_add(1, Ordering::Relaxed);
            }
            ForbiddenQuery::Recheck => {
                RECHECK.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub(super) fn reset() {
        CANDIDATES.store(0, Ordering::Relaxed);
        SELECTION.store(0, Ordering::Relaxed);
        PREPARED.store(0, Ordering::Relaxed);
        PAIR_GIT.store(0, Ordering::Relaxed);
        RECHECK.store(0, Ordering::Relaxed);
    }

    pub(super) fn counts() -> ForbiddenQueryCounts {
        ForbiddenQueryCounts {
            candidates: CANDIDATES.load(Ordering::Relaxed),
            selection: SELECTION.load(Ordering::Relaxed),
            prepared: PREPARED.load(Ordering::Relaxed),
            pair_git: PAIR_GIT.load(Ordering::Relaxed),
            recheck: RECHECK.load(Ordering::Relaxed),
        }
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ForbiddenQueryCounts {
    pub(crate) candidates: usize,
    pub(crate) selection: usize,
    pub(crate) prepared: usize,
    pub(crate) pair_git: usize,
    pub(crate) recheck: usize,
}

#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn reset_forbidden_query_probe() {
    forbidden_query_probe::reset();
}

#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn forbidden_query_probe_counts() -> ForbiddenQueryCounts {
    forbidden_query_probe::counts()
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod snapshot_probe {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SNAPSHOTS: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn record() {
        SNAPSHOTS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn reset() {
        SNAPSHOTS.store(0, Ordering::Relaxed);
    }

    pub(super) fn count() -> usize {
        SNAPSHOTS.load(Ordering::Relaxed)
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn reset_snapshot_probe() {
    snapshot_probe::reset();
}

#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn snapshot_probe_count() -> usize {
    snapshot_probe::count()
}

#[cfg(all(test, any(windows, target_os = "linux")))]
fn provisioned_memory_store() -> (rusqlite::Connection, ScopeGuard, Uuid) {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::state::migrations::get_migrations()
        .to_latest(&mut conn)
        .unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    let guard = crate::change_evidence::scope::ScopeGuard::for_paths(Some(
        crate::change_evidence::scope::CanonicalScopePaths {
            worktree: "C:/dev/probe",
            git: "C:/dev/probe/.git",
            common: "C:/dev/probe/.git",
            state: "C:/dev/probe/.ledgerful",
        },
    ))
    .unwrap();
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    crate::state::storage::change_evidence::resolve_or_provision_write_tx(
        &tx,
        guard.as_bytes(),
        "2026-11-23T00:00:00Z",
    )
    .unwrap();
    let scope = resolve_qualified_tx(&tx, guard.as_bytes()).unwrap();
    tx.commit().unwrap();
    (conn, guard, scope)
}

#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn snapshot_probe_positive_control() -> usize {
    let (conn, guard, _) = provisioned_memory_store();
    snapshot_probe::reset();
    assert!(read_passive_snapshot(&conn, &guard, PassiveRequest::Scope).is_ok());
    snapshot_probe::count()
}

#[cfg(test)]
mod scope_cause_tests {
    use super::*;
    use std::collections::HashSet;
    use strum::IntoEnumIterator;

    /// The variant count of the 0629 site table, written by hand (not taken from the
    /// iterator), so an added or dropped variant is a visible change here.
    const RECORDED_VARIANTS: usize = 33;

    /// The expected code of every variant; no wildcard arm, so a new variant without a row
    /// does not compile.
    fn expected(cause: ScopeCause) -> &'static str {
        match cause {
            ScopeCause::OriginUnset => "origin-unset",
            ScopeCause::OpenScope => "scope-open",
            ScopeCause::GitConfigObserve => "git-config-observe",
            ScopeCause::InventoryChanged => "inventory-changed",
            ScopeCause::InventoryConfirm => "inventory-confirm",
            ScopeCause::GitConfigChanged => "git-config-changed",
            ScopeCause::GitConfigConfirm => "git-config-confirm",
            ScopeCause::StorageScope => "storage-scope",
            ScopeCause::StorageUnavailable => "storage-unavailable",
            ScopeCause::WriteScope => "write-scope",
            ScopeCause::AbsenceUnverified => "absence-unverified",
            ScopeCause::PassiveScope => "scope-guard",
            ScopeCause::PairGuardMoved => "pair-guard-moved",
            ScopeCause::DbRetain => "db-retain",
            ScopeCause::ShmRetain => "shm-retain",
            ScopeCause::DbExclusive => "db-exclusive",
            ScopeCause::DbIdentity => "db-identity-changed",
            ScopeCause::DbHeaderRead => "db-header-read",
            ScopeCause::DbNotCold => "db-not-cold",
            ScopeCause::SidecarState => "sidecar-state",
            ScopeCause::ImmutableOpen => "immutable-open",
            ScopeCause::OpenedIdentity => "opened-identity",
            ScopeCause::ReadGuardMoved => "read-guard-moved",
            ScopeCause::HeapUnavailable => "heap-unavailable",
            ScopeCause::StorageMissing => "storage-missing",
            ScopeCause::ScopeArm => "scope-arm",
            ScopeCause::HeapMissing => "heap-missing",
            ScopeCause::ReadUnsupported => "read-unsupported",
            ScopeCause::GuardUnavailable => "guard-unavailable",
            ScopeCause::PagerUnavailable => "pager-unavailable",
            ScopeCause::CompanionMissing => "companion-missing",
            ScopeCause::NoLiveOwner => "no-live-owner",
            ScopeCause::ChangedDuringRead => "changed-during-read",
        }
    }

    fn code_shape_ok(code: &str) -> bool {
        let mut chars = code.chars();
        code.len() <= 40
            && chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    }

    #[test]
    fn every_variant_has_its_expected_code() {
        let mut seen = HashSet::new();
        for cause in ScopeCause::iter() {
            let code = cause.code();
            assert_eq!(code, expected(cause), "{cause:?}");
            assert!(
                code_shape_ok(code),
                "{cause:?} code {code:?} is not kebab-case <= 40"
            );
            seen.insert(code);
        }
        assert_eq!(ScopeCause::iter().count(), RECORDED_VARIANTS);
        assert_eq!(seen.len(), RECORDED_VARIANTS, "codes are not unique");
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn storage_and_write_errors_keep_their_scope_causes() {
        assert_eq!(
            PassiveReadError::from(EvidenceStorageError::ScopeUnavailable),
            PassiveReadError::ScopeUnavailable(ScopeCause::StorageScope)
        );
        assert_eq!(
            PassiveReadError::from(EvidenceStorageError::StorageUnavailable),
            PassiveReadError::ScopeUnavailable(ScopeCause::StorageUnavailable)
        );
        assert_eq!(
            PassiveReadError::from(EvidenceStorageError::StorageBusy),
            PassiveReadError::StorageBusy
        );
        assert_eq!(
            prepared_error(WriteError::ScopeUnavailable),
            PassiveReadError::ScopeUnavailable(ScopeCause::WriteScope)
        );
    }
}

/// SQLite itself names every table a statement reads, so this also catches a
/// direct query or one inside a helper that the call-site counters would miss.
#[cfg(all(test, any(windows, target_os = "linux")))]
#[test]
fn history_request_reads_no_baseline_attestation_or_prepared_table() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    const FORBIDDEN: [&str; 4] = [
        "analysis_baselines",
        "change_evidence_names",
        "change_evidence_attestations",
        "change_evidence_prepared",
    ];
    let (mut conn, guard, scope) = provisioned_memory_store();
    let oid = |digit: &str| gix::ObjectId::from_hex(digit.repeat(40).as_bytes()).unwrap();
    let proof = ScopedExactPair {
        guard,
        pair: CommitPair {
            head: oid("1"),
            parent: oid("2"),
            head_tree: oid("3"),
            parent_tree: oid("4"),
        },
    };
    let tables = Arc::new(Mutex::new(BTreeSet::new()));
    let seen = Arc::clone(&tables);
    conn.authorizer(Some(move |context: AuthContext<'_>| {
        if let AuthAction::Read { table_name, .. } = context.action {
            seen.lock().unwrap().insert(table_name.to_owned());
        }
        Authorization::Allow
    }))
    .unwrap();

    let read = read_passive_snapshot(
        &conn,
        &guard,
        PassiveRequest::History {
            scope,
            proof: &proof,
        },
    )
    .unwrap();
    assert!(matches!(read.history, Some(Ok(_))));
    let history_tables = std::mem::take(&mut *tables.lock().unwrap());
    assert!(
        history_tables.contains("change_evidence_attempts"),
        "{history_tables:?}"
    );
    for table in FORBIDDEN {
        assert!(!history_tables.contains(table), "{table} was read");
    }

    let evidence = AttestationEvidence::Ordinary;
    read_passive_snapshot(
        &conn,
        &guard,
        PassiveRequest::Full(PassiveSelection {
            scope,
            proof: &proof,
            baseline: None,
            earlier: None,
            attestation: &evidence,
        }),
    )
    .unwrap();
    let full_tables = std::mem::take(&mut *tables.lock().unwrap());
    for table in ["change_evidence_attestations", "change_evidence_prepared"] {
        assert!(full_tables.contains(table), "{table}: {full_tables:?}");
    }
    conn.prepare("SELECT name FROM analysis_baselines").unwrap();
    assert!(tables.lock().unwrap().contains("analysis_baselines"));
}
