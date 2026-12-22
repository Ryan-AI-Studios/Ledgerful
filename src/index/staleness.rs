use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use camino::Utf8Path;
use chrono::Utc;
use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum IndexFreshnessState {
    NeverIndexed,
    FreshEmpty,
    FreshPopulated,
    /// Age-fresh metadata but worktree content-hash drift (check-path only).
    /// Set by [`apply_content_drift_override`]; age-only assess never emits this.
    ContentStalePopulated,
    StaleEmpty,
    StalePopulated,
    Indeterminate,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum EmptyIndexReason {
    RepositoryEmpty,
    NoSupportedFiles,
    AllIndexableCandidatesIgnored,
    FilteredByConfiguration,
    UnknownPartial,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmptyDiscoveryDiagnostics {
    pub visible_files_examined: usize,
    pub ignored_indexable_candidates_lower_bound: usize,
    pub configured_exclusions_lower_bound: usize,
    pub scan_complete: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum FreshnessSource {
    RepositoryMetadata,
    LegacyProjectFiles,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexFreshnessAssessment {
    pub state: IndexFreshnessState,
    pub empty_reason: Option<EmptyIndexReason>,
    pub empty_diagnostics: Option<EmptyDiscoveryDiagnostics>,
    pub last_indexed_at: Option<String>,
    pub days_since_indexed: Option<u64>,
    pub indexed_files: usize,
    pub stale_files: usize,
    pub unindexed_files: usize,
    pub sample_paths: Vec<String>,
    pub source: FreshnessSource,
    pub warnings: Vec<String>,
}

/// Worktree content-hash drift vs stored `project_files.content_hash`.
///
/// Same comparison as `lifecycle::check_status`: a file is drifted when the
/// stored hash is missing or does not match the current worktree bytes.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContentHashDrift {
    /// Files whose stored hash differs from the worktree (includes never-stored).
    pub changed_or_unindexed: usize,
    /// Subset of the above that had no stored row / hash.
    pub unindexed: usize,
    /// Files actually blake3-hashed during this walk (`#[serde(default)]` for
    /// additive JSON round-trip; 0 when MetadataFirst skips).
    #[serde(default)]
    pub hashed: usize,
    /// Deterministic sample paths (sorted, capped).
    pub sample_paths: Vec<String>,
}

impl ContentHashDrift {
    pub fn is_dirty(&self) -> bool {
        self.changed_or_unindexed > 0
    }
}

/// Action selected by light on-demand `--auto-index`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoIndexAction {
    /// Index is time-fresh and content-hash clean.
    None,
    /// NeverIndexed / missing usable floor → full first build.
    FullBootstrap,
    /// Populated (or recoverable empty) time/drift stale → incremental only.
    Incremental { time_stale: bool, drift_stale: bool },
}

/// Epoch written by [`mark_index_stale`] so age-based staleness is immediate.
pub const STALE_EPOCH_RFC3339: &str = "1970-01-01T00:00:00Z";

/// Max sample paths retained on drift / staleness warnings.
const DRIFT_SAMPLE_LIMIT: usize = 5;

/// Whether a stored `project_files` path is a code source subject to discovery.
/// Enrichment rows (README, CI YAML, `.env.example`, …) are excluded so delete
/// drift does not false-positive against non-code index material.
pub(crate) fn is_supported_code_path(relative_path: &str) -> bool {
    use crate::index::orchestrator::{BINARY_EXTENSIONS, SUPPORTED_EXTENSIONS};
    let ext = std::path::Path::new(relative_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    SUPPORTED_EXTENSIONS.contains(&ext) && !BINARY_EXTENSIONS.contains(&ext)
}

pub fn assess_index_freshness(
    storage: &StorageManager,
    threshold_days: u64,
) -> IndexFreshnessAssessment {
    assess_index_freshness_at(storage, threshold_days, Utc::now())
}

/// Apply the index age rule to an already decoded, exact timestamp.
pub(crate) fn age_with_index_timestamp(
    populated: bool,
    indexed_at: chrono::DateTime<Utc>,
    now: chrono::DateTime<Utc>,
    threshold_days: u64,
) -> Option<(IndexFreshnessState, u64)> {
    let days = (now - indexed_at).num_days();
    if days < -1 {
        return None;
    }
    let days = days.max(0) as u64;
    let state = match (days <= threshold_days, populated) {
        (true, true) => IndexFreshnessState::FreshPopulated,
        (true, false) => IndexFreshnessState::FreshEmpty,
        (false, true) => IndexFreshnessState::StalePopulated,
        (false, false) => IndexFreshnessState::StaleEmpty,
    };
    Some((state, days))
}

pub fn assess_index_freshness_at(
    storage: &StorageManager,
    threshold_days: u64,
    now: chrono::DateTime<Utc>,
) -> IndexFreshnessAssessment {
    let conn = storage.get_connection();

    let meta_indexed: Result<Option<String>, rusqlite::Error> = conn.query_row(
        "SELECT value FROM index_metadata WHERE key = 'last_indexed_at'",
        [],
        |row| row.get(0),
    );

    let mut warnings = Vec::new();

    let (source, ts_str, db_err) = match meta_indexed {
        Ok(Some(val)) => (FreshnessSource::RepositoryMetadata, Some(val), false),
        Ok(None) => {
            // Missing table is Ok(None) or Err depending on if table exists.
            // Wait, if table doesn't exist, it returns Err.
            (FreshnessSource::None, None, false)
        }
        Err(e) => {
            if e.to_string().contains("no such table")
                || matches!(e, rusqlite::Error::QueryReturnedNoRows)
            {
                (FreshnessSource::None, None, false)
            } else {
                warnings.push(format!("Database error reading metadata: {}", e));
                (FreshnessSource::None, None, true)
            }
        }
    };

    let (final_source, final_ts, mut warnings) = if db_err {
        (FreshnessSource::RepositoryMetadata, None, warnings)
    } else if source == FreshnessSource::None {
        // Legacy fallback
        let max_indexed: Result<Option<String>, rusqlite::Error> = conn.query_row(
            "SELECT MAX(last_indexed_at) FROM project_files WHERE parse_status != 'DELETED'",
            [],
            |row| row.get(0),
        );
        match max_indexed {
            Ok(Some(val)) => (FreshnessSource::LegacyProjectFiles, Some(val), warnings),
            _ => (FreshnessSource::None, None, warnings),
        }
    } else {
        (source, ts_str, warnings)
    };

    let active_rows: usize = conn
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE parse_status != 'DELETED'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;

    // Age-only assess does not walk the worktree for content drift (cheap path).
    // Real stale_files come from `count_content_hash_drift` via check_status
    // (`apply_content_drift_override`) or try_auto_index.
    let stale_files = 0;

    let dt = match final_ts {
        Some(ref ts) => match chrono::DateTime::parse_from_rfc3339(ts) {
            Ok(d) => Some(d.with_timezone(&Utc)),
            Err(e) => {
                warnings.push(format!("Malformed timestamp in metadata: {}", e));
                None
            }
        },
        None => None,
    };

    let (state, days_since) = if db_err {
        (IndexFreshnessState::Indeterminate, None)
    } else if let Some(parsed) = dt {
        age_with_index_timestamp(active_rows > 0, parsed, now, threshold_days).map_or_else(
            || {
                warnings.push("Future timestamp detected (clock skew).".to_string());
                (IndexFreshnessState::Indeterminate, None)
            },
            |(state, days)| (state, Some(days)),
        )
    } else if (final_source == FreshnessSource::None && active_rows == 0)
        || (final_ts.is_none() && active_rows > 0)
    {
        (IndexFreshnessState::NeverIndexed, None)
    } else {
        (IndexFreshnessState::Indeterminate, None)
    };

    // Age-only assess stays cheap: worktree unindexed count lives in
    // content-hash drift (`try_auto_index` / `count_content_hash_drift`).
    let unindexed_files = 0;

    let mut sample_paths = Vec::new();
    if state == IndexFreshnessState::StalePopulated
        || state == IndexFreshnessState::FreshPopulated
        || state == IndexFreshnessState::ContentStalePopulated
        || state == IndexFreshnessState::Indeterminate
    {
        let mut stmt = conn
            .prepare("SELECT file_path FROM project_files WHERE parse_status != 'DELETED' ORDER BY file_path LIMIT 3")
            .ok();
        if let Some(ref mut stmt) = stmt {
            sample_paths = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .ok()
                .map(|iter| iter.filter_map(|r| r.ok()).collect())
                .unwrap_or_default();
        }
    }

    // Try to load empty_reason if applicable
    let mut empty_reason = None;
    let empty_diagnostics = None;

    if state == IndexFreshnessState::FreshEmpty || state == IndexFreshnessState::StaleEmpty {
        let reason_str: Option<String> = conn
            .query_row(
                "SELECT value FROM index_metadata WHERE key = 'empty_reason'",
                [],
                |row| row.get(0),
            )
            .ok()
            .flatten();

        if let Some(r) = reason_str {
            empty_reason = match r.as_str() {
                "RepositoryEmpty" => Some(EmptyIndexReason::RepositoryEmpty),
                "NoSupportedFiles" => Some(EmptyIndexReason::NoSupportedFiles),
                "AllIndexableCandidatesIgnored" => {
                    Some(EmptyIndexReason::AllIndexableCandidatesIgnored)
                }
                "FilteredByConfiguration" => Some(EmptyIndexReason::FilteredByConfiguration),
                _ => Some(EmptyIndexReason::UnknownPartial),
            };
        }
    }

    IndexFreshnessAssessment {
        state,
        empty_reason,
        empty_diagnostics,
        last_indexed_at: final_ts,
        days_since_indexed: days_since,
        indexed_files: active_rows,
        stale_files,
        unindexed_files,
        sample_paths,
        source: final_source,
        warnings,
    }
}

/// Per-file classification for the parallel content-hash walk (0143 B3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileHashDriftKind {
    Clean,
    Changed,
    Unindexed,
    Unreadable,
}

/// How thoroughly [`count_content_hash_drift_with_budget`] hashes discovered files.
///
/// `try_auto_index` / `index --check` keep [`HashBudget::Full`]. Doctor's
/// age-fresh path uses [`HashBudget::MetadataFirst`] (0232).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashBudget {
    /// Blake3 every readable discovered file (byte source of truth).
    Full,
    /// Skip blake3 when stored size+mtime match, or when the file is unindexed.
    MetadataFirst,
}

/// Stored `project_files` columns used by the budgeted walk.
#[derive(Debug, Clone)]
struct StoredFileRow {
    content_hash: Option<String>,
    file_size: Option<i64>,
    mtime_ns: Option<i64>,
}

/// Truncate filesystem mtime to i64 nanoseconds since Unix epoch.
///
/// Used at **both** discovered-file persist and the budgeted drift walk so skip
/// equality is the same conversion (Windows NTFS 100ns vs FAT 2s). Exact i64
/// equality is the metadata-first skip rule.
pub fn extract_mtime_ns(meta: &std::fs::Metadata) -> Option<i64> {
    let modified = meta.modified().ok()?;
    let duration = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_nanos()).ok()
}

fn blake3_file(file_path: &Utf8Path) -> std::result::Result<String, ()> {
    match crate::util::fs::read_to_string_with_encoding(file_path.as_std_path()) {
        Ok(c) => Ok(blake3::hash(c.as_bytes()).to_hex().to_string()),
        Err(_) => Err(()),
    }
}

/// Classify one discovered file. Returns `(kind, did_hash)`.
fn classify_discovered_hash_drift(
    file_path: &Utf8Path,
    relative: &str,
    stored: &std::collections::HashMap<String, StoredFileRow>,
    budget: HashBudget,
) -> (FileHashDriftKind, bool) {
    match budget {
        HashBudget::Full => match blake3_file(file_path) {
            Err(()) => (FileHashDriftKind::Unreadable, false),
            Ok(current_hash) => {
                let kind = match stored.get(relative) {
                    Some(row) if row.content_hash.as_ref() == Some(&current_hash) => {
                        FileHashDriftKind::Clean
                    }
                    Some(row) if row.content_hash.is_some() => FileHashDriftKind::Changed,
                    Some(_) | None => FileHashDriftKind::Unindexed,
                };
                (kind, true)
            }
        },
        HashBudget::MetadataFirst => match stored.get(relative) {
            None
            | Some(StoredFileRow {
                content_hash: None, ..
            }) => match std::fs::metadata(file_path.as_std_path()) {
                Ok(_) => (FileHashDriftKind::Unindexed, false),
                Err(_) => (FileHashDriftKind::Unreadable, false),
            },
            Some(row) => {
                let stored_hash = match row.content_hash.as_ref() {
                    Some(h) => h,
                    None => return (FileHashDriftKind::Unindexed, false),
                };
                let meta = match std::fs::metadata(file_path.as_std_path()) {
                    Ok(m) => m,
                    Err(_) => return (FileHashDriftKind::Unreadable, false),
                };
                let live_size = meta.len() as i64;
                let live_mtime = extract_mtime_ns(&meta);
                let metadata_match = row.file_size == Some(live_size)
                    && row.mtime_ns.is_some()
                    && live_mtime.is_some()
                    && row.mtime_ns == live_mtime;
                if metadata_match {
                    return (FileHashDriftKind::Clean, false);
                }
                match blake3_file(file_path) {
                    Ok(current_hash) if current_hash == *stored_hash => {
                        (FileHashDriftKind::Clean, true)
                    }
                    Ok(_) => (FileHashDriftKind::Changed, true),
                    Err(()) => (FileHashDriftKind::Unreadable, false),
                }
            }
        },
    }
}

/// Compare worktree supported-source hashes against `project_files.content_hash`.
///
/// Full blake3 walk — used by `try_auto_index` / `index --check`. Doctor's
/// age-fresh path uses [`count_content_hash_drift_with_budget`] with
/// [`HashBudget::MetadataFirst`].
pub fn count_content_hash_drift(
    storage: &StorageManager,
    repo_root: &Utf8Path,
) -> Result<ContentHashDrift> {
    count_content_hash_drift_with_budget(storage, repo_root, HashBudget::Full)
}

/// Compare worktree supported-source hashes against `project_files.content_hash`.
///
/// Walks the same supported-extension set as the indexer. Relative paths are
/// normalized to forward slashes so Windows worktrees match stored rows.
///
/// Per-file hashing is parallelized with rayon (0143); counts and sorted
/// `sample_paths` remain deterministic (collect → sort → cap).
pub fn count_content_hash_drift_with_budget(
    storage: &StorageManager,
    repo_root: &Utf8Path,
    budget: HashBudget,
) -> Result<ContentHashDrift> {
    use crate::index::orchestrator::{BINARY_EXTENSIONS, SUPPORTED_EXTENSIONS};
    use crate::index::walker::RepoWalker;

    let discovered = RepoWalker::new(
        repo_root.to_path_buf(),
        SUPPORTED_EXTENSIONS,
        BINARY_EXTENSIONS,
    )
    .discover_files()?;

    content_hash_drift_for_discovered(storage, repo_root, &discovered, budget)
}

/// Drift comparison over an already-discovered file list.
///
/// Split out of [`count_content_hash_drift_with_budget`] so a caller that must
/// use a different discovery pass (analysis baselines use the strict walk,
/// Track 0601) does not have to walk or hash the tree twice. The comparison
/// itself is unchanged.
pub(crate) fn content_hash_drift_for_discovered(
    storage: &StorageManager,
    repo_root: &Utf8Path,
    discovered: &[camino::Utf8PathBuf],
    budget: HashBudget,
) -> Result<ContentHashDrift> {
    Ok(ContentHashInputs::capture(storage)?.compare(repo_root, discovered, budget))
}

/// The index rows needed for content drift, copied from the caller's read
/// snapshot. Comparison never opens SQLite.
pub(crate) struct ContentHashInputs(std::collections::HashMap<String, StoredFileRow>);

impl ContentHashInputs {
    pub(crate) fn capture(storage: &StorageManager) -> Result<Self> {
        use std::collections::HashMap;
        let conn = storage.get_connection();
        let mut stmt = conn
        .prepare(
            "SELECT file_path, content_hash, file_size, mtime_ns FROM project_files WHERE parse_status != 'DELETED'",
        )
        .into_diagnostic()?;
        let mut stored: HashMap<String, StoredFileRow> = HashMap::new();
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    StoredFileRow {
                        content_hash: row.get(1)?,
                        file_size: row.get(2)?,
                        mtime_ns: row.get(3)?,
                    },
                ))
            })
            .into_diagnostic()?;
        for row in rows {
            let (path, meta) = row.into_diagnostic()?;
            stored.insert(path.replace('\\', "/"), meta);
        }
        Ok(Self(stored))
    }

    pub(crate) fn compare(
        &self,
        repo_root: &Utf8Path,
        discovered: &[camino::Utf8PathBuf],
        budget: HashBudget,
    ) -> ContentHashDrift {
        use rayon::prelude::*;
        let stored = &self.0;
        // Parallel map: metadata (and optional hash) each discovered file.
        let file_results: Vec<(String, FileHashDriftKind, bool)> = discovered
            .par_iter()
            .map(|file_path| {
                let relative = file_path
                    .strip_prefix(repo_root)
                    .unwrap_or(file_path)
                    .as_str()
                    .replace('\\', "/");

                let (kind, did_hash) =
                    classify_discovered_hash_drift(file_path, &relative, stored, budget);
                (relative, kind, did_hash)
            })
            .collect();

        // Sequential reduce: counts + sample candidates (deterministic after sort).
        let mut changed_or_unindexed = 0usize;
        let mut unindexed = 0usize;
        let mut hashed = 0usize;
        let mut sample_paths = Vec::new();
        let mut seen_stored: std::collections::HashSet<String> = std::collections::HashSet::new();

        for (relative, kind, did_hash) in file_results {
            if did_hash {
                hashed += 1;
            }
            seen_stored.insert(relative.clone());
            match kind {
                FileHashDriftKind::Clean => {}
                FileHashDriftKind::Changed | FileHashDriftKind::Unreadable => {
                    changed_or_unindexed += 1;
                    sample_paths.push(relative);
                }
                FileHashDriftKind::Unindexed => {
                    changed_or_unindexed += 1;
                    unindexed += 1;
                    sample_paths.push(relative);
                }
            }
        }

        // Indexed **code** files removed from the worktree are also drift (DoD-4).
        // Ignore enrichment-only rows (docs, CI, .env.example, …) which are not part of
        // supported-extension discovery and must not trigger false deletes.
        // Deleted post-step stays sequential over stored.keys() (unchanged order policy).
        let mut deleted: Vec<String> = stored
            .keys()
            .filter(|path| !seen_stored.contains(*path) && is_supported_code_path(path))
            .cloned()
            .collect();
        deleted.sort();
        for path in deleted {
            changed_or_unindexed += 1;
            sample_paths.push(path);
        }

        // Deterministic samples: sort all candidates then cap (parallel-safe).
        sample_paths.sort();
        sample_paths.truncate(DRIFT_SAMPLE_LIMIT);
        ContentHashDrift {
            changed_or_unindexed,
            unindexed,
            hashed,
            sample_paths,
        }
    }
}

/// Apply content-hash drift onto an age-only assessment (check-path honesty).
///
/// Used by `lifecycle::check_status` after one `count_content_hash_drift` walk.
/// Does **not** reclassify `NeverIndexed` / `Indeterminate` merely because rows
/// or drift exist. Never leaves `FreshPopulated` when `stale_files > 0`.
pub fn apply_content_drift_override(
    mut assessment: IndexFreshnessAssessment,
    drift: &ContentHashDrift,
) -> IndexFreshnessAssessment {
    assessment.stale_files = drift.changed_or_unindexed;
    assessment.unindexed_files = drift.unindexed;
    if !drift.sample_paths.is_empty() {
        // Drift samples are already sorted + capped by count_content_hash_drift.
        assessment.sample_paths = drift.sample_paths.clone();
    }

    assessment.state = state_with_content_drift(assessment.state, drift.is_dirty());

    assessment
}

/// Preserve empty and indeterminate states when a content mismatch is known.
pub(crate) fn state_with_content_drift(
    state: IndexFreshnessState,
    content_drift: bool,
) -> IndexFreshnessState {
    if content_drift && state == IndexFreshnessState::FreshPopulated {
        IndexFreshnessState::ContentStalePopulated
    } else {
        state
    }
}

/// Pure decision for light on-demand auto-index (testable without running indexers).
///
/// Callers must still respect empty-reason early exits (`NoSupportedFiles`, etc.)
/// before invoking this planner for empty assessments.
pub fn plan_auto_index_action(
    assessment: &IndexFreshnessAssessment,
    drift: &ContentHashDrift,
) -> AutoIndexAction {
    match assessment.state {
        IndexFreshnessState::Indeterminate => AutoIndexAction::None,
        IndexFreshnessState::NeverIndexed => AutoIndexAction::FullBootstrap,
        IndexFreshnessState::FreshEmpty
        | IndexFreshnessState::StaleEmpty
        | IndexFreshnessState::FreshPopulated
        | IndexFreshnessState::ContentStalePopulated
        | IndexFreshnessState::StalePopulated => {
            // ContentStalePopulated is always content-stale (not age-stale).
            let time_stale = matches!(
                assessment.state,
                IndexFreshnessState::StaleEmpty | IndexFreshnessState::StalePopulated
            );
            // When state is already ContentStalePopulated, treat as drift_stale
            // even if the pure drift param is empty (override path may plan later).
            let drift_stale =
                drift.is_dirty() || assessment.state == IndexFreshnessState::ContentStalePopulated;
            if time_stale || drift_stale {
                AutoIndexAction::Incremental {
                    time_stale,
                    drift_stale,
                }
            } else {
                AutoIndexAction::None
            }
        }
    }
}

/// Force time-based staleness so the next auto-index / `index --check` sees STALE.
///
/// Used by watch mega-batch safety: refuse unbounded incremental, mark honest
/// staleness, tell the user to run `ledgerful index --full`.
pub fn mark_index_stale(storage: &mut StorageManager) -> Result<()> {
    let conn = storage.get_connection_mut();
    conn.execute(
        "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('last_indexed_at', ?1)",
        [STALE_EPOCH_RFC3339],
    )
    .into_diagnostic()?;
    Ok(())
}

/// Warning emitted when the index has not been refreshed recently.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StalenessWarning {
    /// Approximate number of days since the last index operation completed.
    pub days_since_indexed: u64,
    /// Number of files whose content has changed since they were last indexed.
    pub stale_files: usize,
    /// Number of tracked files that have not been indexed yet.
    #[serde(default)]
    pub unindexed_files: usize,
    /// Sample paths that are stale.
    pub sample_paths: Vec<String>,
    /// Last successful index completion timestamp.
    pub last_indexed_at: Option<String>,
    /// Whether the index is completely missing (no storage found).
    #[serde(default)]
    pub is_missing: bool,
    /// True when content-hash drift (not only age) contributed to staleness.
    #[serde(default)]
    pub is_content_drift: bool,
}

/// Check whether the Tantivy/CozoDB index is stale relative to the configured
/// **time** threshold.
///
/// Returns `Some(StalenessWarning)` when `days_since_indexed > threshold_days`,
/// or when no index has ever been run. Returns `None` when the index is
/// age-fresh. Content-hash drift is evaluated separately by
/// [`count_content_hash_drift`] / [`try_auto_index`].
///
/// # Parameters
///
/// * `storage`  – opened `StorageManager` whose SQLite connection holds the
///   `project_files` table.
/// * `threshold_days` – number of days that may elapse before the index is
///   considered stale (e.g. 3).
pub fn check_index_staleness(
    storage: &StorageManager,
    threshold_days: u64,
) -> Option<StalenessWarning> {
    let assessment = assess_index_freshness(storage, threshold_days);
    match assessment.state {
        IndexFreshnessState::StaleEmpty | IndexFreshnessState::StalePopulated => {
            Some(StalenessWarning {
                days_since_indexed: assessment.days_since_indexed.unwrap_or(999),
                stale_files: assessment.indexed_files,
                unindexed_files: assessment.unindexed_files,
                sample_paths: assessment.sample_paths,
                last_indexed_at: assessment.last_indexed_at,
                is_missing: false,
                is_content_drift: false,
            })
        }
        IndexFreshnessState::NeverIndexed => Some(StalenessWarning {
            days_since_indexed: 999,
            stale_files: 0,
            unindexed_files: assessment.unindexed_files,
            sample_paths: Vec::new(),
            last_indexed_at: None,
            is_missing: true,
            is_content_drift: false,
        }),
        _ => None,
    }
}

/// Wording after the `[STALE]` marker for a staleness warning.
///
/// A stored `days_since_indexed` of 999 is the no-date sentinel; the message
/// is chosen from whether `last_indexed_at` is known, never from that number.
fn staleness_warning_detail(warning: &StalenessWarning) -> String {
    if warning.last_indexed_at.is_none() {
        return "No full index has been recorded.".to_string();
    }
    if warning.is_content_drift && warning.days_since_indexed <= 3 {
        format!(
            "Index content drift: {} changed/unindexed file{} (index age {} day{}).",
            warning.stale_files,
            if warning.stale_files == 1 { "" } else { "s" },
            warning.days_since_indexed,
            if warning.days_since_indexed == 1 {
                ""
            } else {
                "s"
            },
        )
    } else {
        format!(
            "Index is {} day{} old with {} indexed file{} and {} unindexed file{}.",
            warning.days_since_indexed,
            if warning.days_since_indexed == 1 {
                ""
            } else {
                "s"
            },
            warning.stale_files,
            if warning.stale_files == 1 { "" } else { "s" },
            warning.unindexed_files,
            if warning.unindexed_files == 1 {
                ""
            } else {
                "s"
            },
        )
    }
}

/// Command and purpose named by the advice line under a staleness warning.
fn staleness_warning_remedy(warning: &StalenessWarning) -> (&'static str, &'static str) {
    if warning.last_indexed_at.is_none() {
        ("ledgerful index", "to build it")
    } else {
        ("ledgerful index --incremental", "to refresh")
    }
}

/// Command-layer stderr helper for human `[STALE]` banners (0267 Phase 0).
///
/// Kept as `eprintln!` (not `info!(target: "cli_summary")`) so the banner
/// stays on stderr. CLI `info!` product lines go to stdout and would pollute
/// `--json`. Callers: search / ask / hotspots / symbols / dead_code.
pub fn print_staleness_warning(warning: &StalenessWarning) {
    use owo_colors::{OwoColorize, Stream, Style};

    eprintln!(
        "\n{} [STALE] {}",
        "WARN".if_supports_color(Stream::Stderr, |s| s.style(Style::new().yellow().bold())),
        staleness_warning_detail(warning)
    );

    if !warning.sample_paths.is_empty() {
        eprintln!(
            "  Sample paths: {}",
            warning
                .sample_paths
                .join(", ")
                .if_supports_color(Stream::Stderr, |s| s.dimmed())
        );
    }

    let (command, purpose) = staleness_warning_remedy(warning);
    eprintln!(
        "  {} Results may be degraded. Run {} {} (or pass --auto-index on supported commands).",
        crate::output::table::heavy_arrow().if_supports_color(Stream::Stderr, |s| s.blue()),
        command.if_supports_color(Stream::Stderr, |s| s.style(Style::new().cyan().bold())),
        purpose
    );
}

/// Check whether the LEDGERFUL_NON_INTERACTIVE env var is set.
/// When non-empty, interactive prompts (e.g. inquire confirmations) should be skipped.
pub fn is_non_interactive() -> bool {
    std::env::var("LEDGERFUL_NON_INTERACTIVE")
        .ok()
        .is_some_and(|v| !v.is_empty())
}

/// Run `check_index_staleness` and print the warning banner when stale.
/// Returns `true` if a warning was printed.
pub fn warn_if_stale(storage: &StorageManager, threshold_days: u64) -> bool {
    if let Some(warning) = check_index_staleness(storage, threshold_days) {
        print_staleness_warning(&warning);
        true
    } else {
        false
    }
}

/// Wording for the stderr `cli_summary` banner before an incremental auto-index.
///
/// An index whose age is not known (no date, or one that cannot be read) says
/// so. It never prints a made-up number of days.
fn auto_index_incremental_message(
    time_stale: bool,
    drift_stale: bool,
    days_since_indexed: Option<u64>,
    changed_or_unindexed: usize,
) -> String {
    let file_plural = if changed_or_unindexed == 1 { "" } else { "s" };
    match (time_stale, days_since_indexed) {
        (true, None) => "INFO The age of the index is unknown. Running auto-index...".to_string(),
        (true, Some(days)) if drift_stale => format!(
            "INFO Index is time-stale ({days} days) and has content drift ({changed_or_unindexed} file{file_plural}). Running auto-index..."
        ),
        (true, Some(days)) => {
            format!("INFO Index is stale ({days} days old). Running auto-index...")
        }
        (false, _) => format!(
            "INFO Index content drift detected ({changed_or_unindexed} changed/unindexed file{file_plural}). Running auto-index..."
        ),
    }
}

/// Run a light index refresh if the current index is time-stale, never-indexed,
/// or content-hash drift-stale.
///
/// - **NeverIndexed / missing floor** → `full_index()` (bootstrap carve-out).
/// - **Populated time/drift stale** → `incremental_index()` only.
/// - Never SCIP, never `--analyze-graph`.
/// - Builds no call graph (0715); `dead-code --auto-index` does that itself.
///
/// Returns the (possibly re-opened) [`StorageManager`] and the [`AutoIndexAction`]
/// that ran (or `None` on no-op early exits). Callers that open Tantivy (search)
/// must full-rebuild FTS when the action is `FullBootstrap` or `Incremental`.
///
/// `layout` must be the resolved work_root + state_dir (from
/// [`crate::commands::helpers::get_layout`]). Do **not** rebuild layout from
/// `storage.root()`: that path is the parent of `.ledgerful` inferred from the
/// DB path and invents a private state tree under a linked worktree.
pub fn try_auto_index(
    storage: StorageManager,
    threshold_days: u64,
    layout: &Layout,
) -> Result<(StorageManager, AutoIndexAction)> {
    let assessment = assess_index_freshness(&storage, threshold_days);
    match assessment.state {
        IndexFreshnessState::Indeterminate => {
            miette::bail!(
                "Error: Index state is indeterminate (metadata corruption or mismatch). Run 'ledgerful index --repair-metadata' to repair."
            );
        }
        IndexFreshnessState::FreshEmpty | IndexFreshnessState::StaleEmpty => {
            if matches!(
                assessment.empty_reason,
                Some(EmptyIndexReason::NoSupportedFiles)
                    | Some(EmptyIndexReason::AllIndexableCandidatesIgnored)
            ) {
                // 0093: INFO cli_summary lands on stdout; WARN keeps this on stderr.
                tracing::warn!(
                    target: "cli_summary",
                    "Index is up to date (0 indexable files)."
                );
                return Ok((storage, AutoIndexAction::None));
            }
            if matches!(
                assessment.empty_reason,
                Some(EmptyIndexReason::RepositoryEmpty)
            ) {
                miette::bail!(
                    "Error: Index is missing or empty. Run 'ledgerful index' to build it."
                );
            }
        }
        _ => {}
    }

    // Content-hash drift is load-bearing for same-day agent edits (time-fresh
    // alone would no-op). Skip the walk only for pure NeverIndexed bootstrap —
    // empty DB has nothing useful stored, and full_index rebuilds everything.
    let drift = if assessment.state == IndexFreshnessState::NeverIndexed {
        ContentHashDrift::default()
    } else {
        count_content_hash_drift(&storage, &layout.root)?
    };

    let action = plan_auto_index_action(&assessment, &drift);
    if matches!(action, AutoIndexAction::None) {
        return Ok((storage, AutoIndexAction::None));
    }

    use crate::config::model::Config;
    use crate::index::ProjectIndexer;

    // 0093: INFO cli_summary lands on stdout; WARN keeps auto-index banners on stderr.
    match &action {
        AutoIndexAction::FullBootstrap => {
            tracing::warn!(
                target: "cli_summary",
                "INFO Index missing or never built. Running full bootstrap index..."
            );
        }
        AutoIndexAction::Incremental {
            time_stale,
            drift_stale,
        } => {
            let message = auto_index_incremental_message(
                *time_stale,
                *drift_stale,
                assessment.days_since_indexed,
                drift.changed_or_unindexed,
            );
            tracing::warn!(target: "cli_summary", "{}", message);
        }
        AutoIndexAction::None => {}
    }

    // Open write DB under resolved state_dir (shared on linked worktrees).
    let write_storage = StorageManager::init_with_layout(layout)?;

    // Prefer repo config (ignore patterns, thresholds) over bare defaults.
    let index_config =
        crate::config::load::load_config(layout).unwrap_or_else(|_| Config::default());

    // Index analysis root is the current worktree workdir, not state parent.
    let mut indexer = ProjectIndexer::new(write_storage, layout.root.clone(), index_config);
    match &action {
        AutoIndexAction::FullBootstrap => {
            indexer.full_index()?;
        }
        AutoIndexAction::Incremental { .. } => {
            indexer.incremental_index()?;
        }
        AutoIndexAction::None => {
            // Handled above; defensive no-op keeps match exhaustive.
        }
    }

    // Re-open in read-only mode for the caller using the same layout.
    Ok((StorageManager::open_read_only(layout)?, action))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{BINARY_EXTENSIONS, SUPPORTED_EXTENSIONS, walker::RepoWalker};
    use crate::state::migrations::get_migrations;
    use camino::Utf8PathBuf;
    use rusqlite::Connection;
    use std::fs;
    use std::io::Write;

    fn in_memory_storage() -> StorageManager {
        let conn = Connection::open_in_memory().unwrap();
        let mut conn = conn;
        get_migrations().to_latest(&mut conn).unwrap();
        StorageManager::init_from_conn(conn)
    }

    fn write_utf8(path: &std::path::Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    fn insert_file_with_hash(
        storage: &StorageManager,
        path: &str,
        content: &str,
        indexed_at: &str,
    ) {
        let hash = blake3::hash(content.as_bytes()).to_hex().to_string();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at, content_hash) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![path, "OK", indexed_at, hash],
        )
        .unwrap();
    }

    #[test]
    fn staleness_drift_for_discovered_matches_existing_count() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let storage = in_memory_storage();
        write_utf8(root.join("same.rs").as_std_path(), "fn same() {}");
        write_utf8(root.join("new.rs").as_std_path(), "fn added() {}");
        insert_file_with_hash(&storage, "same.rs", "fn same() {}", "2026-11-21T00:00:00Z");
        insert_file_with_hash(
            &storage,
            "deleted.rs",
            "fn deleted() {}",
            "2026-11-21T00:00:00Z",
        );
        let discovered =
            RepoWalker::new(root.to_path_buf(), SUPPORTED_EXTENSIONS, BINARY_EXTENSIONS)
                .discover_files()
                .unwrap();
        let split =
            content_hash_drift_for_discovered(&storage, root, &discovered, HashBudget::Full)
                .unwrap();
        let original = count_content_hash_drift(&storage, root).unwrap();
        assert_eq!(split.changed_or_unindexed, original.changed_or_unindexed);
        assert_eq!(split.unindexed, original.unindexed);
        assert_eq!(split.hashed, original.hashed);
        assert_eq!(split.sample_paths, original.sample_paths);
        assert_eq!(split.sample_paths, ["deleted.rs", "new.rs"]);
    }

    /// Explicit mtime in unix seconds (≥1s deltas in fixtures — FAT/exFAT safe).
    const FIXTURE_MTIME_SECS: i64 = 1_700_000_000;
    const FIXTURE_MTIME_SECS_DELTA: i64 = 1_700_000_002;

    fn set_mtime_secs(path: &std::path::Path, unix_secs: i64) {
        filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(unix_secs, 0)).unwrap();
    }

    fn live_size_and_mtime_ns(path: &std::path::Path) -> (i64, i64) {
        let meta = fs::metadata(path).unwrap();
        (
            meta.len() as i64,
            extract_mtime_ns(&meta).expect("extract_mtime_ns after explicit set"),
        )
    }

    fn insert_file_with_hash_meta(
        storage: &StorageManager,
        path: &str,
        content: &str,
        indexed_at: &str,
        file_size: Option<i64>,
        mtime_ns: Option<i64>,
    ) {
        let hash = blake3::hash(content.as_bytes()).to_hex().to_string();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at, content_hash, file_size, mtime_ns) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![path, "OK", indexed_at, hash, file_size, mtime_ns],
        )
        .unwrap();
    }

    fn insert_file_with_null_hash(
        storage: &StorageManager,
        path: &str,
        indexed_at: &str,
        file_size: Option<i64>,
        mtime_ns: Option<i64>,
    ) {
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at, content_hash, file_size, mtime_ns) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![path, "OK", indexed_at, Option::<String>::None, file_size, mtime_ns],
        )
        .unwrap();
    }

    fn set_last_indexed_at(storage: &StorageManager, ts: &str) {
        let conn = storage.get_connection();
        conn.execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('last_indexed_at', ?1)",
            [ts],
        )
        .unwrap();
    }

    #[test]
    fn staleness_check_fresh() {
        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at) \
             VALUES (?1, ?2, ?3)",
            rusqlite::params!["src/main.rs", "OK", &now],
        )
        .unwrap();
        set_last_indexed_at(&storage, &now);

        let result = check_index_staleness(&storage, 3);
        assert!(result.is_none(), "fresh index should not be stale");
    }

    #[test]
    fn staleness_check_stale() {
        let storage = in_memory_storage();
        let old_date = (Utc::now() - chrono::Duration::days(10)).to_rfc3339();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at) \
             VALUES (?1, ?2, ?3)",
            rusqlite::params!["src/main.rs", "OK", &old_date],
        )
        .unwrap();
        set_last_indexed_at(&storage, &old_date);

        let result = check_index_staleness(&storage, 3);
        assert!(result.is_some(), "stale index should return warning");
        if let Some(warning) = result {
            assert!(
                warning.days_since_indexed >= 10,
                "days_since_indexed should be >= 10, got {}",
                warning.days_since_indexed
            );
            assert!(
                warning.stale_files >= 1,
                "should have at least 1 stale file"
            );
        }
    }

    #[test]
    fn staleness_check_threshold_respected() {
        let storage = in_memory_storage();
        let old_date = (Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at) \
             VALUES (?1, ?2, ?3)",
            rusqlite::params!["src/main.rs", "OK", &old_date],
        )
        .unwrap();
        set_last_indexed_at(&storage, &old_date);

        let result = check_index_staleness(&storage, 1);
        assert!(
            result.is_some(),
            "should be stale with threshold=1 day and age=2 days"
        );
    }

    #[test]
    fn staleness_check_empty_db() {
        let storage = in_memory_storage();
        // No project_files rows at all.
        let result = check_index_staleness(&storage, 3);
        assert!(
            result.is_some(),
            "empty DB should warn as stale to trigger initial index"
        );
        assert_eq!(result.unwrap().days_since_indexed, 999);
    }

    #[test]
    fn staleness_check_clock_skew() {
        let storage = in_memory_storage();
        // future timestamp => clock skew, should not warn
        let future = (Utc::now() + chrono::Duration::days(1)).to_rfc3339();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at) \
             VALUES (?1, ?2, ?3)",
            rusqlite::params!["src/main.rs", "OK", &future],
        )
        .unwrap();
        set_last_indexed_at(&storage, &future);

        let result = check_index_staleness(&storage, 3);
        assert!(result.is_none(), "clock skew should not trigger staleness");
    }

    #[test]
    fn warn_if_stale_prints_when_stale() {
        let storage = in_memory_storage();
        let old_date = (Utc::now() - chrono::Duration::days(10)).to_rfc3339();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at) \
             VALUES (?1, ?2, ?3)",
            rusqlite::params!["src/main.rs", "OK", &old_date],
        )
        .unwrap();
        set_last_indexed_at(&storage, &old_date);

        let result = warn_if_stale(&storage, 3);
        assert!(result, "warn_if_stale should return true when stale");
    }

    /// 0267: command-layer helper keeps `[STALE]` on stderr (`eprintln!`),
    /// not `info!(cli_summary)` which would land on stdout.
    #[test]
    fn warn_if_stale_helper_contains_stale_on_stderr() {
        let src = include_str!("staleness.rs");
        let start = src
            .find("pub fn print_staleness_warning")
            .expect("print_staleness_warning present");
        let end = src[start..]
            .find("\npub fn warn_if_stale")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let helper = &src[start..end];
        assert!(
            helper.contains("[STALE]"),
            "command-layer helper must still emit [STALE]"
        );
        assert!(
            helper.contains("eprintln!"),
            "helper stays eprintln on stderr"
        );
        assert!(
            !helper.contains("tracing::info!") && !helper.contains("tracing::warn!"),
            "do not route STALE through tracing (INFO cli_summary hits stdout)"
        );
    }

    /// 0267: auto-index INFO-class banners use `warn!(cli_summary)` (stderr),
    /// never `info!(cli_summary)` (stdout / `--json` pollution).
    #[test]
    fn try_auto_index_banners_use_warn_cli_summary_not_info() {
        let src = include_str!("staleness.rs");
        let try_start = src
            .find("pub fn try_auto_index")
            .expect("try_auto_index present");
        let try_end = src[try_start..]
            .find("#[cfg(test)]")
            .map(|i| try_start + i)
            .unwrap_or(src.len());
        let try_body = &src[try_start..try_end];
        assert!(
            try_body.contains("tracing::warn!") && try_body.contains("target: \"cli_summary\""),
            "auto-index banners must use warn!(cli_summary) so they stay on stderr"
        );
        assert!(
            !try_body.contains("tracing::info!"),
            "info!(cli_summary) would land on stdout and pollute --json"
        );
        assert!(
            !try_body.contains("eprintln!"),
            "try_auto_index must not eprintln (0267 library tracing)"
        );
    }

    #[test]
    fn staleness_warning_without_index_date_names_full_index_not_999() {
        let warning = StalenessWarning {
            days_since_indexed: 999,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            last_indexed_at: None,
            is_missing: true,
            is_content_drift: false,
        };
        let message = staleness_warning_detail(&warning);
        assert!(
            message.contains("No full index has been recorded"),
            "no-date warning must say no full index was recorded: {message}"
        );
        assert_eq!(
            staleness_warning_remedy(&warning),
            ("ledgerful index", "to build it")
        );
        assert!(
            !message.contains("999") && !message.contains("days old"),
            "no-date warning must not print the 999 sentinel: {message}"
        );
    }

    #[test]
    fn staleness_warning_with_index_date_keeps_age_wording() {
        let warning = StalenessWarning {
            days_since_indexed: 10,
            stale_files: 2,
            unindexed_files: 1,
            sample_paths: Vec::new(),
            last_indexed_at: Some("2026-12-08T00:00:00Z".to_string()),
            is_missing: false,
            is_content_drift: false,
        };
        assert_eq!(
            staleness_warning_detail(&warning),
            "Index is 10 days old with 2 indexed files and 1 unindexed file."
        );
        assert_eq!(
            staleness_warning_remedy(&warning),
            ("ledgerful index --incremental", "to refresh")
        );

        let drift = StalenessWarning {
            days_since_indexed: 0,
            stale_files: 1,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            last_indexed_at: Some("2026-12-18T00:00:00Z".to_string()),
            is_missing: false,
            is_content_drift: true,
        };
        assert_eq!(
            staleness_warning_detail(&drift),
            "Index content drift: 1 changed/unindexed file (index age 0 days)."
        );
    }

    #[test]
    fn auto_index_message_without_known_age_prints_no_day_count() {
        for (time_stale, drift_stale) in [(true, true), (true, false)] {
            assert_eq!(
                auto_index_incremental_message(time_stale, drift_stale, None, 3),
                "INFO The age of the index is unknown. Running auto-index..."
            );
        }
    }

    #[test]
    fn auto_index_message_with_index_date_keeps_old_wording() {
        assert_eq!(
            auto_index_incremental_message(true, false, Some(17), 0),
            "INFO Index is stale (17 days old). Running auto-index..."
        );
        assert_eq!(
            auto_index_incremental_message(true, true, Some(17), 2),
            "INFO Index is time-stale (17 days) and has content drift (2 files). Running auto-index..."
        );
        assert_eq!(
            auto_index_incremental_message(false, true, None, 1),
            "INFO Index content drift detected (1 changed/unindexed file). Running auto-index..."
        );
    }

    #[test]
    fn plan_never_indexed_is_full_bootstrap() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::NeverIndexed,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: None,
            days_since_indexed: None,
            indexed_files: 0,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::None,
            warnings: Vec::new(),
        };
        assert_eq!(
            plan_auto_index_action(&assessment, &ContentHashDrift::default()),
            AutoIndexAction::FullBootstrap
        );
    }

    #[test]
    fn plan_age_fresh_clean_is_none() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::FreshPopulated,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: Some(Utc::now().to_rfc3339()),
            days_since_indexed: Some(0),
            indexed_files: 1,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        };
        assert_eq!(
            plan_auto_index_action(&assessment, &ContentHashDrift::default()),
            AutoIndexAction::None
        );
    }

    #[test]
    fn plan_age_fresh_dirty_is_incremental_drift() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::FreshPopulated,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: Some(Utc::now().to_rfc3339()),
            days_since_indexed: Some(0),
            indexed_files: 1,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        };
        let drift = ContentHashDrift {
            changed_or_unindexed: 2,
            unindexed: 0,
            hashed: 0,
            sample_paths: vec!["src/a.rs".into()],
        };
        assert_eq!(
            plan_auto_index_action(&assessment, &drift),
            AutoIndexAction::Incremental {
                time_stale: false,
                drift_stale: true,
            }
        );
    }

    #[test]
    fn plan_age_stale_is_incremental_time() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::StalePopulated,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: Some((Utc::now() - chrono::Duration::days(10)).to_rfc3339()),
            days_since_indexed: Some(10),
            indexed_files: 1,
            stale_files: 1,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        };
        assert_eq!(
            plan_auto_index_action(&assessment, &ContentHashDrift::default()),
            AutoIndexAction::Incremental {
                time_stale: true,
                drift_stale: false,
            }
        );
    }

    #[test]
    fn content_hash_drift_detects_dirty_and_clean() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let src = root.join("src");
        write_utf8(src.join("lib.rs").as_std_path(), "fn a() {}\n");

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash(&storage, "src/lib.rs", "fn a() {}\n", &now);
        set_last_indexed_at(&storage, &now);

        let clean = count_content_hash_drift(&storage, &root).unwrap();
        assert!(
            !clean.is_dirty(),
            "matching hashes should be clean, got {:?}",
            clean
        );

        write_utf8(src.join("lib.rs").as_std_path(), "fn a() { /* dirty */ }\n");
        let dirty = count_content_hash_drift(&storage, &root).unwrap();
        assert!(dirty.is_dirty(), "edited file should drift");
        assert_eq!(dirty.changed_or_unindexed, 1);
        assert!(dirty.sample_paths.iter().any(|p| p == "src/lib.rs"));
    }

    #[test]
    fn content_hash_drift_detects_unindexed_new_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        write_utf8(root.join("src/lib.rs").as_std_path(), "fn a() {}\n");
        write_utf8(root.join("src/new.rs").as_std_path(), "fn b() {}\n");

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash(&storage, "src/lib.rs", "fn a() {}\n", &now);
        set_last_indexed_at(&storage, &now);

        let drift = count_content_hash_drift(&storage, &root).unwrap();
        assert!(drift.is_dirty());
        assert_eq!(drift.unindexed, 1);
        assert!(drift.sample_paths.iter().any(|p| p == "src/new.rs"));
    }

    #[test]
    fn content_hash_drift_detects_deleted_worktree_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        write_utf8(root.join("src/lib.rs").as_std_path(), "fn a() {}\n");
        // Indexed path gone from the worktree (same-day delete).
        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash(&storage, "src/lib.rs", "fn a() {}\n", &now);
        insert_file_with_hash(&storage, "src/gone.rs", "fn gone() {}\n", &now);
        set_last_indexed_at(&storage, &now);

        let drift = count_content_hash_drift(&storage, &root).unwrap();
        assert!(drift.is_dirty(), "deleted indexed file must count as drift");
        assert!(
            drift.changed_or_unindexed >= 1,
            "expected at least the deleted path"
        );
        assert!(drift.sample_paths.iter().any(|p| p == "src/gone.rs"));
        assert_eq!(
            plan_auto_index_action(&assess_index_freshness(&storage, 3), &drift),
            AutoIndexAction::Incremental {
                time_stale: false,
                drift_stale: true,
            }
        );
    }

    #[test]
    fn content_hash_drift_ignores_enrichment_only_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        write_utf8(root.join("src/lib.rs").as_std_path(), "fn a() {}\n");

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash(&storage, "src/lib.rs", "fn a() {}\n", &now);
        // Enrichment material not in SUPPORTED_EXTENSIONS discovery.
        insert_file_with_hash(&storage, "README.md", "# readme\n", &now);
        insert_file_with_hash(&storage, ".env.example", "FOO=1\n", &now);
        insert_file_with_hash(&storage, ".github/workflows/ci.yml", "name: ci\n", &now);
        set_last_indexed_at(&storage, &now);

        let drift = count_content_hash_drift(&storage, &root).unwrap();
        assert!(
            !drift.is_dirty(),
            "enrichment-only rows must not false-positive delete drift: {:?}",
            drift
        );
    }

    #[test]
    fn content_hash_drift_hashed_deserializes_with_serde_default() {
        let v: ContentHashDrift =
            serde_json::from_str(r#"{"changed_or_unindexed":0,"unindexed":0,"sample_paths":[]}"#)
                .unwrap();
        assert_eq!(v.hashed, 0);
        assert_eq!(v.changed_or_unindexed, 0);
    }

    #[test]
    fn content_hash_drift_metadata_first_all_matching_hashed_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let live = root.join("src/lib.rs");
        write_utf8(live.as_std_path(), "fn a() {}\n");
        set_mtime_secs(live.as_std_path(), FIXTURE_MTIME_SECS);
        let (size, mtime_ns) = live_size_and_mtime_ns(live.as_std_path());

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash_meta(
            &storage,
            "src/lib.rs",
            "fn a() {}\n",
            &now,
            Some(size),
            Some(mtime_ns),
        );
        set_last_indexed_at(&storage, &now);

        let drift =
            count_content_hash_drift_with_budget(&storage, &root, HashBudget::MetadataFirst)
                .unwrap();
        assert_eq!(
            drift.hashed, 0,
            "matching size+mtime must skip blake3: {drift:?}"
        );
        assert_eq!(
            drift.changed_or_unindexed, 0,
            "all-matching must be clean: {drift:?}"
        );
        assert!(!drift.is_dirty());
    }

    #[test]
    fn content_hash_drift_metadata_first_unindexed_hashed_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let indexed = root.join("src/lib.rs");
        let unindexed = root.join("src/new.rs");
        write_utf8(indexed.as_std_path(), "fn a() {}\n");
        write_utf8(unindexed.as_std_path(), "fn b() {}\n");
        set_mtime_secs(indexed.as_std_path(), FIXTURE_MTIME_SECS);
        set_mtime_secs(unindexed.as_std_path(), FIXTURE_MTIME_SECS_DELTA);
        let (size, mtime_ns) = live_size_and_mtime_ns(indexed.as_std_path());

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash_meta(
            &storage,
            "src/lib.rs",
            "fn a() {}\n",
            &now,
            Some(size),
            Some(mtime_ns),
        );
        set_last_indexed_at(&storage, &now);

        let drift =
            count_content_hash_drift_with_budget(&storage, &root, HashBudget::MetadataFirst)
                .unwrap();
        assert_eq!(drift.unindexed, 1, "new.rs must be unindexed: {drift:?}");
        assert_eq!(
            drift.hashed, 0,
            "unindexed discovered file must not blake3: {drift:?}"
        );
        assert!(drift.sample_paths.iter().any(|p| p == "src/new.rs"));
        assert!(drift.is_dirty());
    }

    #[test]
    fn content_hash_drift_metadata_first_null_hash_row_unindexed_hashed_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let live = root.join("src/lib.rs");
        write_utf8(live.as_std_path(), "fn a() {}\n");
        set_mtime_secs(live.as_std_path(), FIXTURE_MTIME_SECS);
        let (size, mtime_ns) = live_size_and_mtime_ns(live.as_std_path());

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_null_hash(&storage, "src/lib.rs", &now, Some(size), Some(mtime_ns));
        set_last_indexed_at(&storage, &now);

        let drift =
            count_content_hash_drift_with_budget(&storage, &root, HashBudget::MetadataFirst)
                .unwrap();
        assert_eq!(
            drift.unindexed, 1,
            "NULL content_hash row must be Unindexed: {drift:?}"
        );
        assert_eq!(
            drift.hashed, 0,
            "NULL content_hash must not blake3: {drift:?}"
        );
        assert!(drift.is_dirty());
    }

    #[test]
    fn content_hash_drift_metadata_first_size_mismatch_is_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let live = root.join("src/lib.rs");
        // Same-length swap so this case is size mismatch (stored size wrong), not
        // an accidental length change from the live rewrite.
        write_utf8(live.as_std_path(), "fn new() {}\n");
        set_mtime_secs(live.as_std_path(), FIXTURE_MTIME_SECS);
        let (live_size, mtime_ns) = live_size_and_mtime_ns(live.as_std_path());
        assert_eq!(
            live_size,
            "fn old() {}\n".len() as i64,
            "fixture lengths must match so stored size is the only mismatch lever"
        );

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        // Stored hash is old content; stored size is deliberately wrong.
        insert_file_with_hash_meta(
            &storage,
            "src/lib.rs",
            "fn old() {}\n",
            &now,
            Some(live_size + 99),
            Some(mtime_ns),
        );
        set_last_indexed_at(&storage, &now);

        let drift =
            count_content_hash_drift_with_budget(&storage, &root, HashBudget::MetadataFirst)
                .unwrap();
        assert!(drift.is_dirty(), "size mismatch + hash drift: {drift:?}");
        assert_eq!(drift.changed_or_unindexed, 1);
        assert_eq!(drift.unindexed, 0);
        assert_eq!(
            drift.hashed, 1,
            "size mismatch must blake3 (not skip): {drift:?}"
        );
        assert!(drift.sample_paths.iter().any(|p| p == "src/lib.rs"));
    }

    #[test]
    fn content_hash_drift_metadata_first_legacy_null_mtime_hash_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let live = root.join("src/lib.rs");
        write_utf8(live.as_std_path(), "fn new() {}\n");
        set_mtime_secs(live.as_std_path(), FIXTURE_MTIME_SECS);
        let (live_size, _) = live_size_and_mtime_ns(live.as_std_path());

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash_meta(
            &storage,
            "src/lib.rs",
            "fn old() {}\n",
            &now,
            Some(live_size),
            None,
        );
        set_last_indexed_at(&storage, &now);

        let drift =
            count_content_hash_drift_with_budget(&storage, &root, HashBudget::MetadataFirst)
                .unwrap();
        assert!(
            drift.is_dirty(),
            "NULL mtime + differing blake3 must be changed: {drift:?}"
        );
        assert_eq!(drift.changed_or_unindexed, 1);
        assert_eq!(drift.hashed, 1, "legacy NULL mtime must blake3: {drift:?}");
    }

    #[test]
    fn content_hash_drift_full_budget_hashes_matching_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let live = root.join("src/lib.rs");
        write_utf8(live.as_std_path(), "fn a() {}\n");
        set_mtime_secs(live.as_std_path(), FIXTURE_MTIME_SECS);
        let (size, mtime_ns) = live_size_and_mtime_ns(live.as_std_path());

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash_meta(
            &storage,
            "src/lib.rs",
            "fn a() {}\n",
            &now,
            Some(size),
            Some(mtime_ns),
        );
        set_last_indexed_at(&storage, &now);

        let full = count_content_hash_drift(&storage, &root).unwrap();
        assert_eq!(full.changed_or_unindexed, 0);
        assert!(
            full.hashed >= 1,
            "Full budget must blake3 even when metadata matches: {full:?}"
        );

        let budgeted =
            count_content_hash_drift_with_budget(&storage, &root, HashBudget::MetadataFirst)
                .unwrap();
        assert_eq!(budgeted.hashed, 0);
        assert_eq!(budgeted.changed_or_unindexed, 0);
    }

    #[test]
    fn content_hash_drift_try_auto_index_and_check_status_keep_full_budget() {
        let staleness = include_str!("staleness.rs");
        let lifecycle = include_str!("orchestrator/lifecycle.rs");
        let doctor = include_str!("../commands/doctor/checks/index.rs");

        let try_start = staleness
            .find("pub fn try_auto_index")
            .expect("try_auto_index present");
        let try_end = staleness[try_start..]
            .find("#[cfg(test)]")
            .map(|i| try_start + i)
            .unwrap_or(staleness.len());
        let try_body = &staleness[try_start..try_end];
        assert!(
            try_body.contains("count_content_hash_drift(&storage, &layout.root)"),
            "try_auto_index must call Full count_content_hash_drift"
        );
        assert!(
            !try_body.contains("HashBudget::MetadataFirst"),
            "try_auto_index must not use MetadataFirst"
        );

        let check_start = lifecycle
            .find("pub fn check_status")
            .expect("check_status present");
        let check_end = lifecycle[check_start..]
            .find("pub fn full_index")
            .map(|i| check_start + i)
            .unwrap_or(lifecycle.len());
        let check_body = &lifecycle[check_start..check_end];
        assert!(
            check_body.contains("count_content_hash_drift(&indexer.storage, &indexer.repo_path)"),
            "check_status (index --check) must call Full count_content_hash_drift"
        );
        assert!(
            !check_body.contains("HashBudget::MetadataFirst"),
            "check_status must not use MetadataFirst"
        );

        assert!(
            doctor.contains("HashBudget::MetadataFirst"),
            "doctor age-fresh path must use MetadataFirst"
        );
        assert!(
            doctor.contains("count_content_hash_drift_with_budget"),
            "doctor must call the budgeted walk"
        );

        let parsing = include_str!("orchestrator/parsing.rs");
        let docs = include_str!("orchestrator/docs.rs");
        assert!(
            parsing.contains("extract_mtime_ns"),
            "parsing persist must fill mtime_ns via extract_mtime_ns"
        );
        assert!(
            lifecycle.contains("extract_mtime_ns"),
            "lifecycle persist must fill mtime_ns via extract_mtime_ns"
        );
        assert!(
            !docs.contains("extract_mtime_ns"),
            "docs.rs must keep NULL mtime (walker never discovers .md)"
        );
    }

    #[test]
    fn age_fresh_plus_dirty_plans_auto_index() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        write_utf8(root.join("src/lib.rs").as_std_path(), "fn dirty() {}\n");

        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        // Stored hash is for different content → drift.
        insert_file_with_hash(&storage, "src/lib.rs", "fn clean() {}\n", &now);
        set_last_indexed_at(&storage, &now);

        let assessment = assess_index_freshness(&storage, 3);
        assert_eq!(assessment.state, IndexFreshnessState::FreshPopulated);
        assert!(check_index_staleness(&storage, 3).is_none());

        let drift = count_content_hash_drift(&storage, &root).unwrap();
        assert!(drift.is_dirty());
        assert_eq!(
            plan_auto_index_action(&assessment, &drift),
            AutoIndexAction::Incremental {
                time_stale: false,
                drift_stale: true,
            }
        );
    }

    #[test]
    fn mark_index_stale_forces_time_stale() {
        let mut storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at) \
             VALUES (?1, ?2, ?3)",
            rusqlite::params!["src/main.rs", "OK", &now],
        )
        .unwrap();
        set_last_indexed_at(&storage, &now);
        assert!(check_index_staleness(&storage, 3).is_none());

        mark_index_stale(&mut storage).unwrap();
        let warning = check_index_staleness(&storage, 3);
        assert!(warning.is_some(), "marked stale should be age-stale");
        let assessment = assess_index_freshness(&storage, 3);
        assert_eq!(assessment.state, IndexFreshnessState::StalePopulated);
        assert_eq!(
            assessment.last_indexed_at.as_deref(),
            Some(STALE_EPOCH_RFC3339)
        );
    }

    // ── 0128: check honesty + ContentStalePopulated ───────────────────────

    #[test]
    fn age_only_assess_stale_files_is_zero_not_row_count() {
        let storage = in_memory_storage();
        let now = Utc::now().to_rfc3339();
        insert_file_with_hash(&storage, "src/a.rs", "fn a() {}\n", &now);
        insert_file_with_hash(&storage, "src/b.rs", "fn b() {}\n", &now);
        set_last_indexed_at(&storage, &now);

        let assessment = assess_index_freshness(&storage, 3);
        assert_eq!(assessment.state, IndexFreshnessState::FreshPopulated);
        assert_eq!(assessment.indexed_files, 2);
        assert_eq!(
            assessment.stale_files, 0,
            "age-only assess must not copy active_rows into stale_files"
        );
        assert_eq!(assessment.unindexed_files, 0);
    }

    #[test]
    fn apply_drift_override_age_fresh_dirty_is_content_stale() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::FreshPopulated,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: Some(Utc::now().to_rfc3339()),
            days_since_indexed: Some(0),
            indexed_files: 10,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        };
        let drift = ContentHashDrift {
            changed_or_unindexed: 7,
            unindexed: 2,
            hashed: 0,
            sample_paths: vec!["src/a.rs".into(), "src/b.rs".into()],
        };
        let out = apply_content_drift_override(assessment, &drift);
        assert_eq!(out.state, IndexFreshnessState::ContentStalePopulated);
        assert_eq!(out.stale_files, 7);
        assert_eq!(out.unindexed_files, 2);
        assert_eq!(out.indexed_files, 10);
        assert_eq!(out.sample_paths, drift.sample_paths);
        assert_ne!(
            out.state,
            IndexFreshnessState::FreshPopulated,
            "never FreshPopulated with stale_files > 0"
        );
    }

    #[test]
    fn apply_drift_override_never_reclassifies_never_indexed() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::NeverIndexed,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: None,
            days_since_indexed: None,
            indexed_files: 3,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::None,
            warnings: Vec::new(),
        };
        let drift = ContentHashDrift {
            changed_or_unindexed: 3,
            unindexed: 3,
            hashed: 0,
            sample_paths: vec!["src/a.rs".into()],
        };
        let out = apply_content_drift_override(assessment, &drift);
        assert_eq!(
            out.state,
            IndexFreshnessState::NeverIndexed,
            "NeverIndexed + rows/drift must not become Fresh*"
        );
        assert_eq!(out.stale_files, 3);
    }

    #[test]
    fn apply_drift_override_fresh_empty_keeps_empty_semantics() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::FreshEmpty,
            empty_reason: Some(EmptyIndexReason::NoSupportedFiles),
            empty_diagnostics: None,
            last_indexed_at: Some(Utc::now().to_rfc3339()),
            days_since_indexed: Some(0),
            indexed_files: 0,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        };
        let drift = ContentHashDrift {
            changed_or_unindexed: 1,
            unindexed: 1,
            hashed: 0,
            sample_paths: vec!["src/a.rs".into()],
        };
        let out = apply_content_drift_override(assessment, &drift);
        assert_eq!(
            out.state,
            IndexFreshnessState::FreshEmpty,
            "FreshEmpty + dirty must not invent ContentStale without populated floor"
        );
        assert_eq!(out.stale_files, 1);
    }

    #[test]
    fn plan_content_stale_populated_is_incremental_drift() {
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::ContentStalePopulated,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: Some(Utc::now().to_rfc3339()),
            days_since_indexed: Some(0),
            indexed_files: 5,
            stale_files: 2,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        };
        // Even with empty drift param, ContentStale implies drift_stale.
        assert_eq!(
            plan_auto_index_action(&assessment, &ContentHashDrift::default()),
            AutoIndexAction::Incremental {
                time_stale: false,
                drift_stale: true,
            }
        );
        let drift = ContentHashDrift {
            changed_or_unindexed: 2,
            unindexed: 0,
            hashed: 0,
            sample_paths: vec!["src/x.rs".into()],
        };
        assert_eq!(
            plan_auto_index_action(&assessment, &drift),
            AutoIndexAction::Incremental {
                time_stale: false,
                drift_stale: true,
            }
        );
    }

    #[test]
    fn never_fresh_populated_when_override_stale_positive() {
        // Defensive: force the hard ban even if state was still FreshPopulated
        // with positive drift counts somehow.
        let assessment = IndexFreshnessAssessment {
            state: IndexFreshnessState::FreshPopulated,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: Some(Utc::now().to_rfc3339()),
            days_since_indexed: Some(0),
            indexed_files: 1,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        };
        let drift = ContentHashDrift {
            changed_or_unindexed: 1,
            unindexed: 0,
            hashed: 0,
            sample_paths: vec!["src/a.rs".into()],
        };
        let out = apply_content_drift_override(assessment, &drift);
        assert!(out.stale_files > 0);
        assert_ne!(out.state, IndexFreshnessState::FreshPopulated);
        assert_eq!(out.state, IndexFreshnessState::ContentStalePopulated);
    }

    /// 0128 B7: search must not full-rebuild FTS when AutoIndexAction is None
    /// (except document_count==0 / explicit --index). Source-level gate.
    /// R1: post-auto-index rebuild must run before semantic early-return.
    #[test]
    fn search_fts_rebuild_gated_on_auto_index_action() {
        let search_src = include_str!("../commands/search/mod.rs");
        assert!(
            search_src.contains("auto_index_ran_work")
                || search_src.contains("AutoIndexAction::FullBootstrap"),
            "search must key FTS rebuild on auto-index action"
        );
        assert!(
            search_src.contains("needs_fts_rebuild"),
            "search must use a single needs_fts_rebuild gate"
        );
        assert!(
            search_src.contains("fts_rebuilt_for_auto_index"),
            "search must track early post-auto-index FTS rebuild (semantic early-return safe)"
        );
        // Ensure Action::None does not alone force rebuild: condition includes
        // FullBootstrap | Incremental, not a blanket rebuild after try_auto_index.
        let try_region = search_src
            .find("try_auto_index")
            .expect("search calls try_auto_index");
        let early_rebuild = search_src
            .find("Post-auto-index full FTS rebuild")
            .expect("early post-auto-index rebuild present");
        let semantic_block = search_src
            .find("if args.semantic")
            .expect("semantic block present");
        let rebuild_region = search_src
            .find("needs_fts_rebuild")
            .expect("needs_fts_rebuild present");
        assert!(
            early_rebuild > try_region && early_rebuild < semantic_block,
            "post-auto-index FTS rebuild must run after try_auto_index and before semantic"
        );
        assert!(
            rebuild_region > try_region,
            "BM25 needs_fts_rebuild gate should follow try_auto_index capture"
        );
        assert!(
            search_src.contains("rebuild_tantivy_index"),
            "search must use shared rebuild_tantivy_index helper"
        );
    }

    /// Reachability: light continuous / on-demand paths must not invoke SCIP.
    #[test]
    fn light_path_sources_are_scip_free_by_construction() {
        let watch = include_str!("../commands/watch.rs");
        let incremental = include_str!("incremental.rs");
        let staleness = include_str!("staleness.rs");

        /// Production source only: drop `#[cfg(test)]` modules and line comments so
        /// policy prose / unit-test string literals cannot trip the gate.
        fn production_code(src: &str) -> String {
            let without_tests = src.split("#[cfg(test)]").next().unwrap_or(src);
            without_tests
                .lines()
                .filter(|l| {
                    let t = l.trim_start();
                    !t.starts_with("//") && !t.starts_with("///") && !t.starts_with("//!")
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        for (name, raw) in [
            ("watch.rs", watch),
            ("incremental.rs", incremental),
            ("staleness.rs", staleness),
        ] {
            let code = production_code(raw).to_ascii_lowercase();
            assert!(
                !code.contains("auto_scip"),
                "{name} must not reference auto_scip on the light path"
            );
            assert!(
                !code.contains("generate_scip"),
                "{name} must not call generate_scip"
            );
            assert!(
                !code.contains("scip::"),
                "{name} must not use scip:: modules"
            );
            assert!(!code.contains("run_scip"), "{name} must not call run_scip");
            assert!(
                !code.contains("--auto-scip"),
                "{name} must not pass --auto-scip"
            );
        }

        // try_auto_index body must only call full_index / incremental_index.
        let try_start = staleness
            .find("pub fn try_auto_index")
            .expect("try_auto_index present");
        let try_end = staleness[try_start..]
            .find("#[cfg(test)]")
            .map(|i| try_start + i)
            .unwrap_or(staleness.len());
        let try_code = production_code(&staleness[try_start..try_end]).to_ascii_lowercase();
        assert!(
            try_code.contains("full_index") && try_code.contains("incremental_index"),
            "try_auto_index must use full/incremental bootstrap paths"
        );
        assert!(
            !try_code.contains("analyze_graph") && !try_code.contains("analyze-graph"),
            "try_auto_index must never run analyze-graph"
        );
    }
}
