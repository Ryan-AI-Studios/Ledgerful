use super::ProjectIndexer;
use crate::index::analysis::analyze_file;
use crate::index::derived_rows::{self, Built, FileRows};
use crate::index::derived_steps::{GO_MODULES_KEY, MANIFESTS_KEY};
use crate::index::durable_tables;
use crate::index::languages::Language;
use crate::index::reorder::ReorderBuffer;
use crate::index::resolve::manifest_digest;
use crate::index::resolve::{
    C_FACTS, C_FACTS_KEY, Family, GO_FACTS, GO_FACTS_KEY, JAVA_FACTS, JAVA_FACTS_KEY, RUST_FACTS,
    RUST_FACTS_KEY, file_family,
};
use crate::index::rows as row_helpers;
use crate::index::types::{ProjectFile, ProjectSymbol, symbol_to_project_symbol};
use crate::index::worker_pool::{
    ParseOptions, ParseStream, ParsedFileJob, SeqMsg, SeqOutcome, WorkerPool,
};
use crate::state::storage::StorageManager;
use camino::Utf8Path;
use indicatif::{ProgressBar, ProgressStyle};
use miette::{IntoDiagnostic, Result};
use rusqlite::OptionalExtension;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, info, warn};

pub fn check_status(indexer: &ProjectIndexer) -> Result<super::IndexStatus> {
    let conn = indexer.storage.get_connection();

    let total_files: usize = conn
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE parse_status != 'DELETED'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .into_diagnostic()? as usize;

    let total_symbols: usize = conn
        .query_row("SELECT COUNT(*) FROM project_symbols", [], |row| {
            row.get::<_, i64>(0)
        })
        .into_diagnostic()? as usize;

    // Age-only assess (cheap) then one content-hash drift walk; override fields
    // so assessment.state / assessment.stale_files match top-level drift counts.
    let age_assessment = crate::index::staleness::assess_index_freshness(
        &indexer.storage,
        indexer.config.index.stale_threshold_days,
    );
    let drift =
        crate::index::staleness::count_content_hash_drift(&indexer.storage, &indexer.repo_path)?;
    let assessment = crate::index::staleness::apply_content_drift_override(age_assessment, &drift);
    let last_indexed_at = assessment.last_indexed_at.clone();

    Ok(super::IndexStatus {
        total_files,
        total_symbols,
        stale_files: drift.changed_or_unindexed,
        last_indexed_at,
        assessment: Some(assessment),
    })
}

/// Options for [`full_index_with`] / [`incremental_index_with`].
#[derive(Clone, Default)]
pub(crate) struct IndexRunOpts {
    /// Worker threads; `0` = the default `1..=4` clamp.
    pub(crate) workers: usize,
    pub(crate) parse: ParseOptions,
}

pub fn full_index(indexer: &mut ProjectIndexer) -> Result<super::IndexStats> {
    full_index_with(indexer, IndexRunOpts::default())
}

pub(crate) fn full_index_with(
    indexer: &mut ProjectIndexer,
    opts: IndexRunOpts,
) -> Result<super::IndexStats> {
    full_index_inner(indexer, opts, None)
}

/// [`full_index_with`] with a fault hook called inside the clear transaction,
/// after the deletes and before `COMMIT` (0620, decision D11: a separate
/// entry point, so `IndexRunOpts` gains no field).
#[cfg(test)]
pub(crate) fn full_index_with_clear_fault(
    indexer: &mut ProjectIndexer,
    opts: IndexRunOpts,
    hook: ClearFault,
) -> Result<super::IndexStats> {
    full_index_inner(indexer, opts, Some(hook))
}

/// One full run (0620 §3.1): discovery and the duplicate-key check hold no
/// write lock; the clear and the pinning of history-referenced file records
/// are one `IMMEDIATE` transaction; parsing holds no write lock; each batch is
/// its own `IMMEDIATE` transaction; `finalize_pinned_files` is one more. Only
/// the clear is atomic with the deletes; the run as a whole is not (D1).
fn full_index_inner(
    indexer: &mut ProjectIndexer,
    opts: IndexRunOpts,
    clear_fault: Option<ClearFault>,
) -> Result<super::IndexStats> {
    indexer.content_cache.clear();
    let start = Instant::now();
    let files = super::discovery::discover_files(indexer)?;
    check_discovered_keys(&indexer.repo_path, &files)?;

    indexer.pinned_files = clear_pinned_inner(&mut indexer.storage, clear_fault.as_ref())?;
    let result = full_index_after_clear(indexer, files, opts, start);
    // Run-scoped: reset on every exit path.
    indexer.pinned_files = PinnedFiles::default();
    result
}

/// Refuse a tree in which two discovered files share one normalized path key
/// (a literal `src\a.rs` next to `src/a.rs` on Unix) before anything changes:
/// both would adopt one record and mix their symbols (0620, D15).
fn check_discovered_keys(repo_path: &Utf8Path, files: &[camino::Utf8PathBuf]) -> Result<()> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for path in files {
        let path = path
            .strip_prefix(repo_path)
            .unwrap_or(path.as_path())
            .as_str();
        let key = PinnedFiles::normalize(path);
        if let Some(previous) = seen.insert(key.clone(), path) {
            return Err(miette::miette!(
                "Full index refused: source files {previous} and {path} share the path key `{key}`. \
                 Nothing was changed."
            ));
        }
    }
    Ok(())
}

fn full_index_after_clear(
    indexer: &mut ProjectIndexer,
    files: Vec<camino::Utf8PathBuf>,
    opts: IndexRunOpts,
    start: Instant,
) -> Result<super::IndexStats> {
    let pb = create_progress_bar(files.len());
    let pool = WorkerPool::new(opts.workers);
    let repo_path = indexer.repo_path.clone();

    let stream = pool.process_parsing_with(
        files,
        Some(pb.clone()),
        move |path| parse_source_file(&repo_path, path),
        opts.parse,
    )?;

    let stats = collect_results(indexer, stream, true);
    pb.finish_and_clear();
    let stats = stats?;
    finalize_pinned_files(
        &mut indexer.storage,
        &indexer.pinned_files,
        &indexer.repo_path,
    )?;
    store_index_metadata(indexer)?;
    report_indexed_repo_size_for_timing(&indexer.storage);

    let duration_ms = start.elapsed().as_millis() as u64;
    info!("Full index complete in {}ms", duration_ms);
    Ok(super::IndexStats {
        duration_ms,
        ..stats
    })
}

/// Parse one discovered file into its rows (shared by full and incremental).
fn parse_source_file(repo_path: &Utf8Path, path: &Utf8Path) -> Result<ParsedFileJob> {
    let relative = path.strip_prefix(repo_path).unwrap_or(path);
    let outcome = analyze_file(relative.as_std_path(), repo_path.as_std_path());

    if outcome.analysis_status.symbols == crate::impact::packet::AnalysisStatus::ExtractionFailed {
        for warning in &outcome.analysis_warnings {
            warn!("{warning}");
        }
    }

    let now = chrono::Utc::now().to_rfc3339();
    let meta = fs::metadata(path).ok();
    let mut pf = ProjectFile {
        id: None,
        file_path: relative.to_string().replace('\\', "/"),
        language: relative
            .extension()
            .and_then(Language::from_extension)
            .map(|l| format!("{:?}", l)),
        content_hash: None,
        git_blob_oid: None,
        file_size: meta.as_ref().map(|m| m.len() as i64),
        mtime_ns: meta
            .as_ref()
            .and_then(crate::index::staleness::extract_mtime_ns),
        parser_version: super::PARSER_VERSION.to_string(),
        parse_status: if outcome.analysis_status.symbols
            == crate::impact::packet::AnalysisStatus::Ok
        {
            "OK".to_string()
        } else {
            "PARSE_FAILED".to_string()
        },
        last_indexed_at: now.clone(),
    };

    let mut bindings = Vec::new();
    if let Some(content) = outcome.content.as_ref() {
        pf.content_hash = Some(blake3::hash(content.as_bytes()).to_hex().to_string());
        match crate::index::references::extract_file_bindings(path.as_std_path(), content) {
            Ok(Some(mut b)) => {
                if let Err(e) =
                    crate::index::call_facts::add_call_facts(path.as_std_path(), content, &mut b)
                {
                    warn!("Call facts extraction failed for {}: {}", path, e);
                }
                bindings = b;
            }
            Ok(None) => {}
            Err(e) => {
                warn!("Binding extraction failed for {}: {}", path, e);
            }
        }
    }

    let ps = outcome
        .symbols
        .unwrap_or_default()
        .into_iter()
        .map(|s| symbol_to_project_symbol(&s, 0, &now))
        .collect();

    Ok(ParsedFileJob {
        file: pf,
        symbols: ps,
        bindings,
        content: outcome.content,
        rows: None,
    })
}

pub fn incremental_index(indexer: &mut ProjectIndexer) -> Result<super::IndexStats> {
    incremental_index_with(indexer, IndexRunOpts::default())
}

// 0628: test-only seam fired right after discovery in `incremental_index_with`,
// so a test can play another writer (`watch`) at that exact point.
#[cfg(test)]
thread_local! {
    static AFTER_DISCOVERY: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn incremental_index_with(
    indexer: &mut ProjectIndexer,
    opts: IndexRunOpts,
) -> Result<super::IndexStats> {
    indexer.content_cache.clear();
    let start = Instant::now();
    // 0628: the database snapshot comes first. A row that another writer
    // (`watch`) adds or re-indexes after this point differs from its snapshot
    // (or has none), so the revalidation in `remove_deleted_files` skips it even
    // when discovery below no longer sees the file.
    let existing_files = load_existing_files(&indexer.storage)?;
    let current_files = super::discovery::discover_files(indexer)?;
    #[cfg(test)]
    AFTER_DISCOVERY.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
    let existing_paths: Vec<_> = existing_files
        .iter()
        .map(|file| {
            let raw_path = file.file_path.as_str();
            let relative = if raw_path.contains('\\') {
                Cow::Owned(raw_path.replace('\\', "/"))
            } else {
                Cow::Borrowed(raw_path)
            };
            (relative, file)
        })
        .collect();
    let mut representatives: HashMap<&str, &ProjectFile> = HashMap::new();
    for (relative, file) in &existing_paths {
        let relative = relative.as_ref();
        let file = *file;
        let is_canonical = file.file_path == relative;
        representatives
            .entry(relative)
            .and_modify(|current| {
                // The canonical spelling wins. Among legacy spellings, use
                // the first raw path in lexical order.
                if is_canonical
                    || (current.file_path != relative && file.file_path < current.file_path)
                {
                    *current = file;
                }
            })
            .or_insert(file);
    }
    // 0762: Rust rows of an older release lack the facts that a call is matched
    // against, so all Rust files are read once more. 0881: and their
    // routes were read from the text, not the syntax.
    let reread_rust = lacks_facts(&indexer.storage, RUST_FACTS_KEY, RUST_FACTS)?;
    // 0785, 0786: the same for scripts that can hold JSX, which were read
    // without it. 0796: and for every file that can hold functions of one name
    // inside others, which shared a row. 0799: and which names they are given.
    // 0802: and the functions that are generators or expressions. 0803: and
    // what each gives as a module. 0814: and the function that a module is.
    // 0815: and the methods that a script writes on its own names. 0818: and
    // which classes it gives out. 0822: and which declare their constructor.
    // 0823: and Python files for the calls that a class makes on itself. 0826:
    // and forms that the grammar cannot read. 0845: and which names of a class
    // are no method. 0846: and what `X.name = Y` gives a function or a class.
    // 0882: and Python files for their routes.
    // 0884: and the Express and Fastify routes, which are read from the syntax.
    // 0909: and Python files for what `dead-code` takes as unknown.
    let reread_scripts = lacks_facts(&indexer.storage, SCRIPT_FACTS_KEY, SCRIPT_FACTS)?;
    // 0868: and C and C++ files, for the marks of declarations and internal
    // linkage and for the source files that they include.
    let reread_c = lacks_facts(&indexer.storage, C_FACTS_KEY, C_FACTS)?;
    // 0870: and Java files, for their imports and what their types declare.
    let reread_java = lacks_facts(&indexer.storage, JAVA_FACTS_KEY, JAVA_FACTS)?;
    // 0877: and Go files, for what their declarations say of types. 0883: and
    // for their routes.
    let reread_go = lacks_facts(&indexer.storage, GO_FACTS_KEY, GO_FACTS)?;
    let mut files_to_reindex = Vec::new();
    let mut current_relatives: std::collections::HashSet<String> = std::collections::HashSet::new();

    for file_path in &current_files {
        let relative = file_path
            .strip_prefix(&indexer.repo_path)
            .unwrap_or(file_path)
            .to_string()
            .replace('\\', "/");
        current_relatives.insert(relative.clone());
        if let Some(existing) = representatives.get(relative.as_str()) {
            match crate::util::fs::read_to_string_with_encoding(file_path.as_std_path()) {
                Ok(content) => {
                    let hash = blake3::hash(content.as_bytes()).to_hex().to_string();
                    if existing.content_hash.as_deref() != Some(&hash)
                        || (reread_rust && relative.ends_with(".rs"))
                        || (reread_c && file_family(&relative) == Some(Family::C))
                        || (reread_java && file_family(&relative) == Some(Family::Java))
                        || (reread_go && file_family(&relative) == Some(Family::Go))
                        || (reread_scripts
                            && [
                                ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts", ".py",
                            ]
                            .iter()
                            .any(|e| relative.ends_with(e)))
                    {
                        files_to_reindex.push(file_path.clone());
                    }
                }
                Err(_) => {
                    files_to_reindex.push(file_path.clone());
                }
            }
        } else {
            files_to_reindex.push(file_path.clone());
        }
    }

    // Reconcile deletions for **code** sources only. Enrichment rows (docs, CI,
    // .env.example, …) are stored outside supported-extension discovery and must
    // not be treated as worktree removals on light-path incremental refresh.
    let mut deleted: Vec<_> = existing_paths
        .iter()
        .filter(|(relative, _)| {
            !current_relatives.contains(relative.as_ref())
                && is_supported_code_source_path(relative)
        })
        .collect();
    deleted.sort_unstable_by(|(left_key, left), (right_key, right)| {
        (left_key, &left.file_path).cmp(&(right_key, &right.file_path))
    });
    // Match watch-delete: prune dependents + symbols, then mark file DELETED,
    // for every deleted path in one transaction.
    let candidates: Vec<_> = deleted.into_iter().map(|(_, file)| *file).collect();
    if !candidates.is_empty() {
        remove_deleted_files(indexer, &candidates)?;
    }

    if files_to_reindex.is_empty() {
        // Deletion-only refresh still advances index metadata so time-fresh +
        // content-clean is honest after auto-index.
        store_index_metadata(indexer)?;
        // Still report existing indexed size (no new walk) when nothing changed.
        report_indexed_repo_size_for_timing(&indexer.storage);
        return Ok(super::IndexStats {
            duration_ms: start.elapsed().as_millis() as u64,
            files_indexed: 0,
            symbols_indexed: 0,
            parse_failures: 0,
            skipped_binary: 0,
            skipped_unsupported: 0,
        });
    }

    let pb = create_progress_bar(files_to_reindex.len());
    let pool = WorkerPool::new(opts.workers);
    let repo_path = indexer.repo_path.clone();
    // Over the whole changed set, before the first batch.
    let derive = indexer.derive_rows
        && derived_rows::within_limit(files_to_reindex.iter().map(|path| path.as_std_path()));

    let stream = pool.process_parsing_with(
        files_to_reindex,
        Some(pb.clone()),
        move |path| {
            let mut job = parse_source_file(&repo_path, path)?;
            if derive {
                job.rows = Some(derived_rows::derive_file_rows(
                    &job.file.file_path,
                    job.file.language.as_deref(),
                    job.content.as_deref(),
                    &job.symbols,
                ));
            }
            Ok(job)
        },
        opts.parse,
    )?;

    let stats = collect_results(indexer, stream, false);
    pb.finish_and_clear();
    let stats = stats?;
    store_index_metadata(indexer)?;
    report_indexed_repo_size_for_timing(&indexer.storage);

    Ok(super::IndexStats {
        duration_ms: start.elapsed().as_millis() as u64,
        ..stats
    })
}

/// 0628: the whole deletion phase is one IMMEDIATE transaction (see upsert_batch) and
/// each candidate is revalidated under the writer lock against the exact row the
/// discovery snapshot saw: same row id, same status, same content hash, same index time.
/// Discovery ran before the lock, so another writer (a running `watch`) may have
/// re-indexed, replaced or already tombstoned a candidate since; such a candidate is
/// skipped, never clobbered. A replacement that matches in all four columns is not
/// detectable here and does not need to be: the file is gone from disk and the next
/// incremental run evaluates it again. An error returns before commit and the dropped
/// transaction rolls back.
fn remove_deleted_files(
    indexer: &mut ProjectIndexer,
    candidates: &[&ProjectFile],
) -> Result<usize> {
    let tx = indexer
        .storage
        .get_connection_mut()
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .into_diagnostic()?;
    let mut confirmed: Vec<&str> = Vec::new();
    for seen in candidates {
        let raw_path = seen.file_path.as_str();
        let now: Option<(i64, String, Option<String>, String)> = tx
            .query_row(
                "SELECT id, parse_status, content_hash, last_indexed_at FROM project_files WHERE file_path = ?1",
                [raw_path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .into_diagnostic()?;
        if let Some((id, status, hash, indexed_at)) = now
            && status != "DELETED"
            && seen.id == Some(id)
            && status == seen.parse_status
            && hash == seen.content_hash
            && indexed_at == seen.last_indexed_at
        {
            confirmed.push(raw_path);
        }
    }
    if !confirmed.is_empty() {
        let before = derived_rows::before_delete(&tx, &confirmed)?;
        row_helpers::delete_files_index_rows_on(&tx, &confirmed)?;
        for raw_path in &confirmed {
            tx.execute(
                "UPDATE project_files SET parse_status = 'DELETED' WHERE file_path = ?1",
                [raw_path],
            )
            .into_diagnostic()?;
        }
        derived_rows::restore(&tx, &before, Built::NOTHING_TO_BUILD, std::iter::empty())?;
        crate::index::route_prefixes::compose(&tx)?;
    }
    tx.commit().into_diagnostic()?;
    Ok(confirmed.len())
}

/// Best-effort opportunistic repo size for self-timing: sum of already-known
/// `project_files.file_size` (populated while indexing). Never starts a new walk.
/// File counts alone are not written — only real byte totals.
#[cfg(feature = "self-timing")]
fn report_indexed_repo_size_for_timing(storage: &StorageManager) {
    let Ok(sum) = storage.get_connection().query_row(
        "SELECT COALESCE(SUM(file_size), 0) FROM project_files WHERE parse_status != 'DELETED'",
        [],
        |row| row.get::<_, i64>(0),
    ) else {
        return;
    };
    if sum > 0 {
        crate::observability::self_timing::set_current_repo_size_bytes(sum as u64);
    }
}

#[cfg(not(feature = "self-timing"))]
fn report_indexed_repo_size_for_timing(_storage: &StorageManager) {}

/// Collects parse results and writes them **in input order** (0619): the
/// reorder buffer releases a result only after every earlier one, so fresh
/// full-index ids follow the walker's sorted order whatever the worker count
/// or completion order.
///
/// Errors (and returns only after every worker joined):
/// - a parse panic or a lost result, on arrival, whatever its position;
/// - a channel that ended with results missing;
/// - a batch write error.
///
/// On error the partial batch is **not** flushed; batches already committed
/// stay (the pre-existing partial-index state, see `0619` spec §2).
pub fn collect_results(
    indexer: &mut ProjectIndexer,
    stream: ParseStream,
    is_full: bool,
) -> Result<super::IndexStats> {
    let mut stream = stream;
    let mut summary = ReorderSummary::default();
    let collected = collect_in_order(indexer, &stream, is_full, &mut summary);
    // Close admission and join every worker on all paths, including `?`.
    let joined = stream.shutdown();
    let snapshot = stream.admission().snapshot();
    debug!(
        target: "ledgerful::index::reorder",
        stall_ms = summary.stall.as_millis() as u64,
        max_stall_ms = summary.max_stall.as_millis() as u64,
        high_water_files = snapshot.high_water_files,
        high_water_bytes = snapshot.high_water_bytes,
        high_water_buffered = summary.high_water_buffered,
        taken = snapshot.taken,
        outstanding_bytes = snapshot.outstanding_bytes,
        "reorder summary"
    );
    let stats = collected?;
    joined?;
    Ok(stats)
}

#[derive(Default)]
struct ReorderSummary {
    /// Time the collector waited while a later result was already buffered.
    stall: std::time::Duration,
    max_stall: std::time::Duration,
    high_water_buffered: usize,
}

#[derive(Default)]
struct PendingBatch {
    files: Vec<ProjectFile>,
    symbols: Vec<Vec<ProjectSymbol>>,
    bindings: Vec<Vec<crate::index::bindings::FileBinding>>,
    rows: Vec<Option<FileRows>>,
}

impl PendingBatch {
    fn flush(
        &mut self,
        storage: &mut StorageManager,
        pinned: &mut PinnedFiles,
        is_full: bool,
    ) -> Result<()> {
        if self.files.is_empty() {
            return Ok(());
        }
        if is_full {
            insert_batch_pinned(storage, &self.files, &self.symbols, &self.bindings, pinned)?;
        } else {
            upsert_batch_with_rows(
                storage,
                &self.files,
                &self.symbols,
                &self.bindings,
                &self.rows,
            )?;
        }
        self.files.clear();
        self.symbols.clear();
        self.bindings.clear();
        self.rows.clear();
        Ok(())
    }
}

fn collect_in_order(
    indexer: &mut ProjectIndexer,
    stream: &ParseStream,
    is_full: bool,
    summary: &mut ReorderSummary,
) -> Result<super::IndexStats> {
    let mut files_indexed = 0;
    let mut symbols_indexed = 0;
    let mut parse_failures = 0;
    let mut batch = PendingBatch::default();
    let mut buffer: ReorderBuffer<SeqMsg> = ReorderBuffer::new();

    loop {
        let waited_from = Instant::now();
        let stalled = buffer.buffered() > 0;
        let Some(msg) = stream.recv() else {
            break;
        };
        if stalled {
            let waited = waited_from.elapsed();
            summary.stall += waited;
            summary.max_stall = summary.max_stall.max(waited);
        }
        stream.observe_arrival(msg.seq);
        match &msg.outcome {
            SeqOutcome::Panicked(reason) => {
                return Err(miette::miette!(
                    "index worker failed on {}: {}",
                    msg.path,
                    reason
                ));
            }
            SeqOutcome::Lost(reason) => {
                return Err(miette::miette!(
                    "index worker failed on {}: {}",
                    msg.path,
                    reason
                ));
            }
            SeqOutcome::Parsed(_) | SeqOutcome::Failed(_) => {}
        }
        let ready = buffer
            .push(msg.seq, msg)
            .map_err(|e| miette::miette!("index worker pool: {e}"))?;
        summary.high_water_buffered = summary.high_water_buffered.max(buffer.high_water());
        for (seq, msg) in ready {
            match msg.outcome {
                SeqOutcome::Parsed(job) => {
                    let ParsedFileJob {
                        file: pf,
                        symbols: ps,
                        bindings,
                        content,
                        rows,
                    } = *job;
                    if let Some(content) = content {
                        indexer.content_cache.insert(pf.file_path.clone(), content);
                    }
                    if pf.parse_status == "PARSE_FAILED" {
                        parse_failures += 1;
                    } else {
                        files_indexed += 1;
                    }
                    symbols_indexed += ps.len();

                    // Incremental: the old rows are deleted inside the batch
                    // transaction (`upsert_batch`), never ahead of it.
                    batch.files.push(pf);
                    batch.symbols.push(ps);
                    batch.bindings.push(bindings);
                    batch.rows.push(rows);
                }
                SeqOutcome::Failed(err) => {
                    warn!("Parallel index failure for {}: {}", msg.path, err);
                    parse_failures += 1;
                }
                // Fatal outcomes return on arrival above.
                SeqOutcome::Panicked(_) | SeqOutcome::Lost(_) => {}
            }
            // Credit is released when the result leaves the reorder buffer.
            stream.admission().drained(seq);
            if batch.files.len() >= super::BATCH_SIZE {
                batch.flush(&mut indexer.storage, &mut indexer.pinned_files, is_full)?;
            }
        }
    }

    let total = stream.total();
    if buffer.next() < total {
        let missing = total - buffer.received();
        return Err(miette::miette!(
            "index worker pool ended with {missing} of {total} results missing"
        ));
    }

    batch.flush(&mut indexer.storage, &mut indexer.pinned_files, is_full)?;

    Ok(super::IndexStats {
        files_indexed,
        symbols_indexed,
        parse_failures,
        skipped_binary: 0,
        skipped_unsupported: 0,
        duration_ms: 0,
    })
}

/// Tables `full_index` clears, children first (0613: the repair publish uses
/// the same order and `durable_tables` asserts the classification matches).
pub(crate) const CLEARED_BY_FULL_INDEX: [&str; 17] = [
    "symbol_centrality",
    "structural_edges",
    "file_uses",
    "api_routes",
    "route_mounts",
    "data_models",
    "observability_patterns",
    "test_mapping",
    "ci_gates",
    "env_references",
    "env_declarations",
    "project_docs",
    "project_topology",
    "file_bindings",
    "project_symbols",
    "project_files",
    // 0095 DoD-10: scip_indices must not outlive the rows it describes
    "scip_indices",
];

/// Test-only fault hook inside the clear transaction (after the deletes,
/// before `COMMIT`); production passes `None`.
pub(crate) type ClearFault = Arc<dyn Fn(&rusqlite::Connection) -> Result<()> + Send + Sync>;

/// History-referenced `project_files` records kept by the clear (0620 §3.1).
#[derive(Debug, Default, Clone)]
pub(crate) struct PinnedFiles {
    /// Normalized path → retained id (unambiguous: checked in the clear).
    by_path: HashMap<String, i64>,
    /// Every history-referenced id → its normalized path (`None` = no record).
    before: BTreeMap<i64, Option<String>>,
    /// Retained ids this run rewrote.
    adopted: HashSet<i64>,
}

impl PinnedFiles {
    /// The path key `parse_source_file` stores (`/` separators).
    pub(crate) fn normalize(path: &str) -> String {
        path.replace('\\', "/")
    }
}

/// Clears the derived tables for a full index. History-referenced file
/// records are kept (0620); see [`clear_project_data_pinned`]. Test-only since
/// 0620: production runs the clear through `full_index_inner`.
#[cfg(test)]
pub fn clear_project_data(storage: &mut StorageManager) -> Result<()> {
    clear_project_data_pinned(storage).map(|_| ())
}

/// The atomic, pin-aware clear (0620 §3.1). One `BEGIN IMMEDIATE`
/// transaction: schema dependency check, every `CLEARED_BY_FULL_INDEX` delete
/// (the `project_files` one keeps history-referenced records), a refusal when
/// two retained records share one normalized path, then `COMMIT`. Any error
/// rolls everything back. Ids that history references but that have no
/// record are neither refused nor re-pointed (D4).
#[cfg(test)]
pub(crate) fn clear_project_data_pinned(storage: &mut StorageManager) -> Result<PinnedFiles> {
    clear_pinned_inner(storage, None)
}

fn clear_pinned_inner(
    storage: &mut StorageManager,
    fault: Option<&ClearFault>,
) -> Result<PinnedFiles> {
    let conn = storage.get_connection_mut();
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .into_diagnostic()?;
    // Dependency rules only (D10): "Nothing was changed" covers this
    // transaction, not the later batches or finalize.
    let inv = durable_tables::inventory(&tx)?;
    inv.check_dependencies_for("Full index")?;
    let referenced = durable_tables::history_file_map(&tx, &inv)?;

    tx.execute_batch(
        "DROP TABLE IF EXISTS temp.full_index_pinned_ids;
         CREATE TEMP TABLE full_index_pinned_ids (id INTEGER PRIMARY KEY);",
    )
    .into_diagnostic()?;
    {
        let mut stmt = tx
            .prepare("INSERT INTO temp.full_index_pinned_ids (id) VALUES (?1)")
            .into_diagnostic()?;
        for id in referenced.keys() {
            stmt.execute([id]).into_diagnostic()?;
        }
    }
    // Before the deletes: it looks for the rows.
    crate::index::centrality::mark_stale(&tx)?;
    for table in CLEARED_BY_FULL_INDEX {
        if table == "project_files" {
            tx.execute(
                "DELETE FROM main.project_files \
                 WHERE id NOT IN (SELECT id FROM temp.full_index_pinned_ids)",
                [],
            )
            .into_diagnostic()?;
        } else {
            tx.execute(&format!("DELETE FROM main.{table}"), [])
                .into_diagnostic()?;
        }
    }
    row_helpers::forget_call_graph_build(&tx)?;

    // The retained records: exactly the live history-referenced ones.
    let retained: Vec<(i64, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, file_path FROM main.project_files ORDER BY id")
            .into_diagnostic()?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .into_diagnostic()?
            .collect::<rusqlite::Result<_>>()
            .into_diagnostic()?
    };
    let mut pinned = PinnedFiles::default();
    for (id, path) in retained {
        let key = PinnedFiles::normalize(&path);
        if let Some(other) = pinned.by_path.insert(key.clone(), id) {
            // Dropping `tx` rolls the clear back.
            return Err(miette::miette!(
                "Full index refused: history-referenced file records {other} and {id} share the path `{key}`. \
                 Nothing was changed."
            ));
        }
    }
    pinned.before = referenced
        .into_iter()
        .map(|(id, path)| (id, path.map(|p| PinnedFiles::normalize(&p))))
        .collect();

    if let Some(hook) = fault {
        hook(&tx)?;
    }
    tx.execute_batch("DROP TABLE temp.full_index_pinned_ids;")
        .into_diagnostic()?;
    tx.commit().into_diagnostic()?;
    Ok(pinned)
}

/// A full batch with no pinned records. Test-only since 0620: production
/// flushes through `insert_batch_pinned`.
#[cfg(test)]
pub fn insert_batch(
    storage: &mut StorageManager,
    files: &[ProjectFile],
    symbols: &[Vec<ProjectSymbol>],
    bindings: &[Vec<crate::index::bindings::FileBinding>],
) -> Result<()> {
    insert_batch_pinned(
        storage,
        files,
        symbols,
        bindings,
        &mut PinnedFiles::default(),
    )
}

#[cfg(test)]
thread_local! {
    /// Begin-to-commit hold of each full-batch transaction on this thread
    /// (0620 D14/D19 evidence).
    pub(crate) static BATCH_HOLDS: std::cell::RefCell<Vec<std::time::Duration>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// One full batch in one `IMMEDIATE` transaction (0620 §3.2, §3.2b). It reads
/// the id floor and the existing records for its paths before its first
/// write, so it takes the write lock up front (same reason as
/// [`upsert_batch_with_rows`]). Per file, the record that ends up holding the path is
/// found, never assumed absent: a retained (pinned) id wins, then a record a
/// concurrent writer created for the path, else a new allocator id. Symbols
/// and bindings use that id, never `last_insert_rowid()`.
pub(crate) fn insert_batch_pinned(
    storage: &mut StorageManager,
    files: &[ProjectFile],
    symbols: &[Vec<ProjectSymbol>],
    bindings: &[Vec<crate::index::bindings::FileBinding>],
    pinned: &mut PinnedFiles,
) -> Result<()> {
    let conn = storage.get_connection_mut();
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .into_diagnostic()?;
    #[cfg(test)]
    let began = Instant::now();
    let mut alloc = row_helpers::FileIdAllocator::begin(&tx)?;

    // 1. Pinned id `P` and existing record `C` per file (normalized key).
    let mut plan: Vec<(String, Option<i64>, Option<i64>)> = Vec::with_capacity(files.len());
    let mut existing_paths: Vec<String> = Vec::new();
    for pf in files {
        let key = PinnedFiles::normalize(&pf.file_path);
        let pinned_id = pinned.by_path.get(&key).copied();
        let current = row_helpers::find_file_id_by_exact_path(&tx, &key)?;
        if current.is_some() {
            existing_paths.push(key.clone());
        }
        plan.push((key, pinned_id, current));
    }
    // 2. Replace whatever symbols and dependents those records carry (a
    //    concurrent incremental may have written them after the clear). No-op
    //    in the common case.
    let refs: Vec<&str> = existing_paths.iter().map(String::as_str).collect();
    row_helpers::delete_files_index_rows_on(&tx, &refs)?;
    // Every batch changes symbols, also one with no earlier rows to delete.
    row_helpers::forget_call_graph_build(&tx)?;

    // 3. Which id survives, then 4. symbols and bindings under it.
    for (i, pf) in files.iter().enumerate() {
        let (key, pinned_id, current) = &plan[i];
        let file_id = match (*pinned_id, *current) {
            (None, None) => {
                let id = alloc.allocate()?;
                row_helpers::insert_file_row_with_id(&tx, id, pf)?;
                id
            }
            (None, Some(c)) => {
                row_helpers::adopt_file_row(&tx, c, pf)?;
                c
            }
            (Some(p), None) => {
                row_helpers::adopt_file_row(&tx, p, pf)?;
                pinned.adopted.insert(p);
                p
            }
            (Some(p), Some(c)) if c == p => {
                row_helpers::adopt_file_row(&tx, p, pf)?;
                pinned.adopted.insert(p);
                p
            }
            (Some(p), Some(c)) => {
                if durable_tables::history_references_file(&tx, c)? {
                    return Err(miette::miette!(
                        "Full index refused to merge file records {p} and {c} for `{key}`: CI history \
                         references both. This batch was rolled back."
                    ));
                }
                tx.execute("DELETE FROM project_files WHERE id = ?1", [c])
                    .into_diagnostic()?;
                row_helpers::adopt_file_row(&tx, p, pf)?;
                pinned.adopted.insert(p);
                p
            }
        };
        for ps in &symbols[i] {
            row_helpers::insert_symbol_row(&tx, ps, file_id)?;
        }
        let file_bindings = bindings.get(i).map(Vec::as_slice).unwrap_or(&[]);
        row_helpers::replace_file_bindings(&tx, file_id, file_bindings)?;
    }
    tx.commit().into_diagnostic()?;
    #[cfg(test)]
    BATCH_HOLDS.with(|holds| holds.borrow_mut().push(began.elapsed()));
    Ok(())
}

/// After the last batch (0620 §3.3), one `IMMEDIATE` transaction: a retained
/// record the run did not rewrite is tombstoned (`DELETED`) when its file is
/// gone and left byte-identical when it is present (0613's rule, D2; the
/// stored path is judged with `/` separators). Then every history-referenced
/// id must resolve exactly as before (same normalized path, or still no
/// record), else roll back and fail.
fn finalize_pinned_files(
    storage: &mut StorageManager,
    pinned: &PinnedFiles,
    repo_path: &Utf8Path,
) -> Result<()> {
    if pinned.before.is_empty() {
        return Ok(());
    }
    let conn = storage.get_connection_mut();
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .into_diagnostic()?;
    let mut retained: Vec<(&String, &i64)> = pinned.by_path.iter().collect();
    retained.sort();
    for (key, id) in retained {
        if pinned.adopted.contains(id) {
            continue;
        }
        if !repo_path.join(key).exists() {
            tx.execute(
                "UPDATE project_files SET parse_status = 'DELETED' WHERE id = ?1",
                [id],
            )
            .into_diagnostic()?;
        }
    }
    let mut moved: Vec<String> = Vec::new();
    for (id, before) in &pinned.before {
        let now: Option<String> = tx
            .query_row(
                "SELECT file_path FROM project_files WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()
            .into_diagnostic()?;
        let now = now.map(|p| PinnedFiles::normalize(&p));
        if &now != before {
            moved.push(format!(
                "{id} ({} -> {})",
                before.as_deref().unwrap_or("missing"),
                now.as_deref().unwrap_or("missing")
            ));
        }
    }
    if !moved.is_empty() {
        return Err(miette::miette!(
            "History would point at a different file after the full index: {}",
            moved.join(", ")
        ));
    }
    tx.commit().into_diagnostic()
}

/// [`upsert_batch_with_rows`] with no derived rows, so they stay marked.
#[cfg(test)]
pub fn upsert_batch(
    storage: &mut StorageManager,
    files: &[ProjectFile],
    symbols: &[Vec<ProjectSymbol>],
    bindings: &[Vec<crate::index::bindings::FileBinding>],
) -> Result<()> {
    upsert_batch_with_rows(storage, files, symbols, bindings, &[])
}

/// One incremental batch: the old rows of its files go and the new ones come in
/// one transaction, with the derived rows in `rows` (one entry for each file).
pub(crate) fn upsert_batch_with_rows(
    storage: &mut StorageManager,
    files: &[ProjectFile],
    symbols: &[Vec<ProjectSymbol>],
    bindings: &[Vec<crate::index::bindings::FileBinding>],
    rows: &[Option<FileRows>],
) -> Result<()> {
    let fits = derived_rows::within_row_limit(rows.iter().flatten());
    let conn = storage.get_connection_mut();
    // IMMEDIATE: the batch reads the main database (to collect the batch's
    // file and symbol ids) before its first write. A DEFERRED transaction
    // would take a read snapshot first, and the later upgrade to a write
    // fails at once with SQLITE_BUSY / SQLITE_BUSY_SNAPSHOT when another
    // connection writes meanwhile; taking the write lock up front makes the
    // busy timeout apply instead. (0619, Codex round 4.) Dropping the
    // transaction on an error path rolls it back.
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .into_diagnostic()?;
    // 0619: delete the batch's old symbols and dependents in the same
    // transaction as their replacement, so an aborted run (fatal worker
    // result, write error) leaves the previous rows intact; errors propagate
    // and roll the whole batch back. Set-based (one statement per table and
    // column for the whole batch), so the writer lock is not held across a
    // dependent-table scan per file.
    let paths: Vec<&str> = files.iter().map(|pf| pf.file_path.as_str()).collect();
    let before = derived_rows::before_delete(&tx, &paths)?;
    row_helpers::delete_files_index_rows_on(&tx, &paths)?;
    let ids = upsert_batch_rows(&tx, files, symbols, bindings)?;
    let batch: Option<Vec<(i64, &str, &FileRows)>> = files
        .iter()
        .zip(&ids)
        .zip(rows)
        .map(|((pf, id), rows)| rows.as_ref().map(|r| (*id, pf.file_path.as_str(), r)))
        .collect();
    let built = match batch {
        Some(batch) if fits && rows.len() == files.len() => derived_rows::write_rows(&tx, &batch)?,
        _ => Built::NOT_BUILT,
    };
    let names = symbols.iter().flatten().map(|ps| ps.symbol_name.as_str());
    derived_rows::restore(&tx, &before, built, names)?;
    crate::index::route_prefixes::compose(&tx)?;
    tx.commit().into_diagnostic()
}

/// The insert half of [`upsert_batch`], on the caller's transaction (old rows
/// already deleted).
pub(crate) fn upsert_batch_rows(
    tx: &rusqlite::Connection,
    files: &[ProjectFile],
    symbols: &[Vec<ProjectSymbol>],
    bindings: &[Vec<crate::index::bindings::FileBinding>],
) -> Result<Vec<i64>> {
    // 0620 (D7): new records take ids from the shared allocator, never
    // SQLite's implicit `max(rowid) + 1`.
    let mut alloc = row_helpers::FileIdAllocator::begin(tx)?;
    let mut ids = Vec::with_capacity(files.len());
    for (i, pf) in files.iter().enumerate() {
        let file_id = row_helpers::upsert_file_row_allocated(tx, &mut alloc, pf)?;
        for ps in &symbols[i] {
            row_helpers::insert_symbol_row(tx, ps, file_id)?;
        }
        let file_bindings = bindings.get(i).map(Vec::as_slice).unwrap_or(&[]);
        row_helpers::replace_file_bindings(tx, file_id, file_bindings)?;
        ids.push(file_id);
    }
    Ok(ids)
}

/// The `go.mod` files above the indexed Go files, as one digest; `None` when
/// there is none.
fn go_modules_digest(
    conn: &rusqlite::Connection,
    repo: &std::path::Path,
) -> Result<Option<String>> {
    let mut read = conn
        .prepare(
            "SELECT file_path FROM project_files \
             WHERE file_path LIKE '%.go' AND COALESCE(parse_status, '') <> 'DELETED'",
        )
        .into_diagnostic()?;
    let mut folders = std::collections::BTreeSet::new();
    let paths = read
        .query_map([], |row| row.get::<_, String>(0))
        .into_diagnostic()?;
    for path in paths {
        let path = path.into_diagnostic()?.replace('\\', "/");
        let mut folder = path.as_str();
        while let Some((above, _)) = folder.rsplit_once('/') {
            folders.insert(above.to_string());
            folder = above;
        }
        folders.insert(String::new());
    }
    let mut hasher = blake3::Hasher::new();
    let mut found = false;
    for folder in folders {
        if let Ok(text) = std::fs::read(repo.join(&folder).join("go.mod")) {
            found = true;
            hasher.update(folder.as_bytes());
            hasher.update(&[0]);
            hasher.update(blake3::hash(&text).as_bytes());
        }
    }
    Ok(found.then(|| hasher.finalize().to_hex().to_string()))
}

/// [`manifest_digest`] of the files that are indexed and not deleted, which are
/// the ones that the call graph is built from.
fn resolver_manifests_digest(
    conn: &rusqlite::Connection,
    repo: &std::path::Path,
) -> Result<String> {
    let mut read = conn
        .prepare(
            "SELECT file_path FROM project_files WHERE COALESCE(parse_status, '') <> 'DELETED'",
        )
        .into_diagnostic()?;
    let files = read
        .query_map([], |row| row.get::<_, String>(0))
        .into_diagnostic()?
        .collect::<std::result::Result<Vec<_>, _>>()
        .into_diagnostic()?;
    manifest_digest(&files, |path| std::fs::read_to_string(repo.join(path)).ok()).into_diagnostic()
}

pub fn store_index_metadata(indexer: &mut ProjectIndexer) -> Result<()> {
    let repo_path = indexer.repo_path.clone();
    let conn = indexer.storage.get_connection_mut();
    let tx = conn.unchecked_transaction().into_diagnostic()?;
    let now = chrono::Utc::now().to_rfc3339();
    for (key, value) in [
        ("parser_version", super::PARSER_VERSION),
        ("last_indexed_at", &now),
        ("index_version", "1"),
        ("schema_version", "1"),
        (RUST_FACTS_KEY, RUST_FACTS),
        (SCRIPT_FACTS_KEY, SCRIPT_FACTS),
        (C_FACTS_KEY, C_FACTS),
        (JAVA_FACTS_KEY, JAVA_FACTS),
        (GO_FACTS_KEY, GO_FACTS),
    ] {
        tx.execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) VALUES (?1, ?2)",
            (key, value),
        )
        .into_diagnostic()?;
    }

    match go_modules_digest(&tx, repo_path.as_std_path())? {
        Some(digest) => tx.execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) VALUES (?1, ?2)",
            (GO_MODULES_KEY, digest),
        ),
        None => tx.execute(
            "DELETE FROM index_metadata WHERE key = ?1",
            [GO_MODULES_KEY],
        ),
    }
    .into_diagnostic()?;

    let manifests = resolver_manifests_digest(&tx, repo_path.as_std_path())?;
    tx.execute(
        "INSERT OR REPLACE INTO index_metadata (key, value) VALUES (?1, ?2)",
        (MANIFESTS_KEY, manifests),
    )
    .into_diagnostic()?;

    // Honest HEAD metadata for verify fast-scope staleness (0135).
    // When git HEAD is resolvable, persist it; when unresolvable (non-git,
    // unborn HEAD, discovery failure), DELETE any prior head_hash so a
    // previous git context cannot leave a stale value.
    let head_hash = crate::git::repo::open_repo(indexer.repo_path.as_std_path())
        .ok()
        .and_then(|repo| crate::git::repo::get_head_info(&repo).ok())
        .and_then(|(hash, _branch)| hash);
    if let Some(ref hash) = head_hash {
        tx.execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('head_hash', ?1)",
            [hash.as_str()],
        )
        .into_diagnostic()?;
    } else {
        tx.execute("DELETE FROM index_metadata WHERE key = 'head_hash'", [])
            .into_diagnostic()?;
    }

    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE parse_status = 'OK'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if count == 0 {
        let walker = crate::index::walker::RepoWalker::new(
            indexer.repo_path.clone(),
            super::SUPPORTED_EXTENSIONS,
            super::BINARY_EXTENSIONS,
        );
        let (reason, diag) = walker.discover_empty_reason();

        let reason_str = serde_json::to_string(&reason).into_diagnostic()?;
        let diag_str = serde_json::to_string(&diag).into_diagnostic()?;

        tx.execute("INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('empty_reason', ?1), ('empty_diagnostics', ?2)",
                     rusqlite::params![reason_str, diag_str]).into_diagnostic()?;
    } else {
        tx.execute(
            "DELETE FROM index_metadata WHERE key IN ('empty_reason', 'empty_diagnostics')",
            [],
        )
        .into_diagnostic()?;
    }

    tx.commit().into_diagnostic()?;
    Ok(())
}

/// Marks an index whose JavaScript, TypeScript and Python files were read with
/// JSX (0785), with a row for each function of one name (0796) and with what
/// they say about their plain calls (0799), with its generators, function
/// expressions and `exports.name` as functions (0802), with what they give
/// to a file that imports them as a module (0803), with the function that
/// `module.exports = ..` gives out (0814), with the methods that they write on a
/// prototype (0815), with the classes that they give out (0818), with the
/// class that `this` and `super` mean and private methods (0816), with the
/// classes that declare their constructor (0822), with the calls that a class
/// of Python makes on itself (0823), with a second reading of the forms that
/// the grammar cannot read (0826), with what a call on an object of a class may
/// not be (0845), and with the names that a script writes on a function or a
/// class as `X.name = Y` (0846), and with what a written type can take from them (0847),
/// with Flask and FastAPI routes that are read from the syntax tree (0882), and
/// with the routes that the syntax of Express and Fastify gives (0884), and with
/// the mounts of routers of other files (0889), and with the classes above each
/// class (0898), and with the return types of Python (0903), also those that
/// name the class through a module (0904), and with the bases of each class of
/// Python as written (0906), and with the calls of Python on a call or a literal
/// that have no target by the name alone (0908), and with the methods that Python
/// calls outside functions and the functions that a decorator can keep (0909),
/// and with the objects that a module holds (0911).
const SCRIPT_FACTS_KEY: &str = "script_facts";
const SCRIPT_FACTS: &str = "31";

/// Whether a release without the marker `key` = `value` wrote this index.
fn lacks_facts(storage: &StorageManager, key: &str, value: &str) -> Result<bool> {
    storage
        .get_connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM index_metadata WHERE key = 'parser_version') \
             AND NOT EXISTS(SELECT 1 FROM index_metadata WHERE key = ?1 AND value = ?2)",
            [key, value],
            |row| row.get(0),
        )
        .into_diagnostic()
}

/// Code sources that `discover_files` can see (not enrichment-only rows).
pub(crate) fn is_supported_code_source_path(relative_path: &str) -> bool {
    let ext = std::path::Path::new(relative_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    super::SUPPORTED_EXTENSIONS.contains(&ext) && !super::BINARY_EXTENSIONS.contains(&ext)
}

fn load_existing_files(storage: &StorageManager) -> Result<Vec<ProjectFile>> {
    let conn = storage.get_connection();
    let mut stmt = conn.prepare("SELECT id, file_path, language, content_hash, git_blob_oid, file_size, mtime_ns, parser_version, parse_status, last_indexed_at FROM project_files WHERE parse_status != 'DELETED'").into_diagnostic()?;
    let rows = stmt
        .query_map([], |row| {
            Ok(ProjectFile {
                id: Some(row.get(0)?),
                file_path: row.get(1)?,
                language: row.get(2)?,
                content_hash: row.get(3)?,
                git_blob_oid: row.get(4)?,
                file_size: row.get(5)?,
                mtime_ns: row.get(6)?,
                parser_version: row.get(7)?,
                parse_status: row.get(8)?,
                last_indexed_at: row.get(9)?,
            })
        })
        .into_diagnostic()?;
    rows.collect::<Result<Vec<_>, _>>().into_diagnostic()
}

fn create_progress_bar(total: usize) -> ProgressBar {
    let pb = ProgressBar::new(total as u64);
    pb.set_style(
        ProgressStyle::with_template("Indexing: {pos}/{len} files... {spinner}")
            .unwrap_or_else(|_| ProgressStyle::with_template("{pos}/{len}").unwrap()),
    );
    pb
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;
    use crate::state::migrations::get_migrations;
    use camino::Utf8PathBuf;
    use rusqlite::Connection;
    use std::fs;
    use std::process::Command;

    #[test]
    fn clear_project_data_clears_scip_indices() {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO scip_indices (index_path, blake3_hash, indexed_at) \
             VALUES ('/tmp/x.scip', 'abc', datetime('now'))",
            [],
        )
        .unwrap();
        let before: i64 = conn
            .query_row("SELECT COUNT(*) FROM scip_indices", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, 1);

        let mut storage = StorageManager::init_from_conn(conn);
        clear_project_data(&mut storage).unwrap();

        let after: i64 = storage
            .get_connection()
            .query_row("SELECT COUNT(*) FROM scip_indices", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            after, 0,
            "DoD-10: scip_indices must clear with project data"
        );
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command")
    }

    fn init_repo_with_commit(dir: &std::path::Path) {
        assert!(git(dir, &["init", "-b", "main"]).status.success());
        assert!(
            git(dir, &["config", "user.email", "test@example.com"])
                .status
                .success()
        );
        assert!(git(dir, &["config", "user.name", "test"]).status.success());
        fs::write(dir.join("README.md"), "head\n").unwrap();
        assert!(git(dir, &["add", "."]).status.success());
        assert!(git(dir, &["commit", "-m", "init"]).status.success());
    }

    /// B7 / F-0135-02: resolvable git HEAD → `index_metadata.head_hash` INSERT.
    #[test]
    fn store_index_metadata_writes_head_hash_when_head_resolvable() {
        let dir = tempfile::tempdir().expect("tempdir");
        init_repo_with_commit(dir.path());

        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let repo_path =
            Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 temp path");
        let mut indexer = ProjectIndexer::new(storage, repo_path, Config::default());

        store_index_metadata(&mut indexer).expect("store_index_metadata");

        let written: String = indexer
            .storage()
            .get_connection()
            .query_row(
                "SELECT value FROM index_metadata WHERE key = 'head_hash'",
                [],
                |r| r.get(0),
            )
            .expect("head_hash row must exist when HEAD is resolvable");

        let repo = crate::git::repo::open_repo(dir.path()).expect("open_repo");
        let (expected, _) = crate::git::repo::get_head_info(&repo).expect("get_head_info");
        let expected = expected.expect("committed repo must have HEAD hash");
        assert_eq!(
            written, expected,
            "head_hash must match resolvable git HEAD"
        );
    }

    /// B7 / F-0135-02: unresolvable HEAD (non-git root) → DELETE prior head_hash.
    #[test]
    fn store_index_metadata_deletes_head_hash_when_head_unresolvable() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Intentionally *not* a git repo — open_repo fails → DELETE path.

        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'stale_deadbeef')",
            [],
        )
        .unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let repo_path =
            Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 temp path");
        let mut indexer = ProjectIndexer::new(storage, repo_path, Config::default());

        store_index_metadata(&mut indexer).expect("store_index_metadata");

        let count: i64 = indexer
            .storage()
            .get_connection()
            .query_row(
                "SELECT COUNT(*) FROM index_metadata WHERE key = 'head_hash'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            count, 0,
            "unresolvable HEAD must DELETE prior head_hash, not leave stale value"
        );
    }

    // ---- 0619: deterministic insertion order (RED first) -------------------

    fn red_symbol(qualified: String, name: &str, line: i32) -> ProjectSymbol {
        ProjectSymbol {
            id: None,
            file_id: 0,
            qualified_name: qualified,
            symbol_name: name.to_string(),
            symbol_kind: "Function".to_string(),
            visibility: Some("public".to_string()),
            entrypoint_kind: "INTERNAL".to_string(),
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: Some(line),
            line_end: Some(line),
            byte_start: Some(line * 10),
            byte_end: Some(line * 10 + 5),
            signature_hash: None,
            metadata: None,
            confidence: 1.0,
            evidence: None,
            last_indexed_at: "now".to_string(),
        }
    }

    /// A two-symbol job built from the path alone (no disk read).
    fn synthetic_job(path: &camino::Utf8Path) -> ParsedFileJob {
        let rel = path
            .as_str()
            .trim_start_matches("/repo/")
            .replace('\\', "/");
        ParsedFileJob {
            file: ProjectFile {
                id: None,
                file_path: rel.clone(),
                language: Some("Rust".to_string()),
                content_hash: None,
                git_blob_oid: None,
                file_size: None,
                mtime_ns: None,
                parser_version: "1".to_string(),
                parse_status: "OK".to_string(),
                last_indexed_at: "now".to_string(),
            },
            symbols: vec![
                red_symbol(format!("{rel}::alpha"), "alpha", 1),
                red_symbol(format!("{rel}::beta"), "beta", 2),
            ],
            bindings: Vec::new(),
            content: None,
            rows: None,
        }
    }

    fn red_paths(n: usize) -> Vec<Utf8PathBuf> {
        (0..n)
            .map(|i| Utf8PathBuf::from(format!("/repo/src/f{i:02}.rs")))
            .collect()
    }

    fn memory_indexer() -> ProjectIndexer {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        ProjectIndexer::new(
            StorageManager::init_from_conn(conn),
            Utf8PathBuf::from("/repo"),
            Config::default(),
        )
    }

    type FileIds = Vec<(i64, String)>;
    type SymbolKeys = std::collections::BTreeMap<i64, (String, String, String)>;

    fn id_maps(indexer: &ProjectIndexer) -> (FileIds, SymbolKeys) {
        let conn = indexer.storage().get_connection();
        let mut stmt = conn
            .prepare("SELECT id, file_path FROM project_files ORDER BY id")
            .unwrap();
        let files = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT ps.id, pf.file_path, ps.qualified_name, ps.symbol_kind \
                 FROM project_symbols ps JOIN project_files pf ON pf.id = ps.file_id",
            )
            .unwrap();
        let symbols = stmt
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        (files, symbols)
    }

    /// Runs the production `process_parsing` → `collect_results` path on a
    /// spawned thread. With `gate_first`, the first input path does not
    /// return until another result has been **enqueued** (`pb.inc` follows
    /// the send), forcing it to arrive later than at least one peer.
    /// Returns `(file ids, symbol keys, gate expired)`.
    fn run_ids_case(workers: usize, gate_first: bool) -> (FileIds, SymbolKeys, bool) {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let files = red_paths(12);
            let first = files[0].clone();
            let pb = ProgressBar::hidden();
            let observer = pb.clone();
            let expired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let expired_in = expired.clone();
            let mut indexer = memory_indexer();
            let rx = WorkerPool::new(workers)
                .process_parsing(files, Some(pb), move |path| {
                    if gate_first && path == first {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(5);
                        while observer.position() < 1 {
                            if std::time::Instant::now() > deadline {
                                expired_in.store(true, std::sync::atomic::Ordering::SeqCst);
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                    }
                    Ok(synthetic_job(path))
                })
                .unwrap();
            let stats = collect_results(&mut indexer, rx, true);
            let maps = id_maps(&indexer);
            let _ = done_tx.send((
                stats.map(|s| s.files_indexed),
                maps,
                expired.load(std::sync::atomic::Ordering::SeqCst),
            ));
        });
        let (stats, (files, symbols), expired) = done_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("subject must finish within 20 s");
        assert_eq!(stats.ok(), Some(12), "all 12 files indexed");
        (files, symbols, expired)
    }

    /// 0619 DoD-1 (RED on base): file and symbol ids must not depend on the
    /// order in which parallel workers finish.
    #[test]
    fn collect_results_ids_independent_of_completion_order() {
        let (files_a, symbols_a, expired_a) = run_ids_case(1, false);
        let (files_b, symbols_b, expired_b) = run_ids_case(4, true);
        assert!(!expired_a && !expired_b, "the enqueue gate must not expire");
        let expected: Vec<(i64, String)> = (0..12)
            .map(|i| (i as i64 + 1, format!("src/f{i:02}.rs")))
            .collect();
        assert_eq!(files_a, expected, "workers=1: file ids follow input order");
        assert_eq!(
            files_b, expected,
            "workers=4 with a slow first file: file ids must still follow input order"
        );
        assert_eq!(
            symbols_a, symbols_b,
            "symbol id -> (path, qualified name, kind) must match across runs"
        );
    }

    /// 0619 DoD-5 (RED on base): a parser panic on a non-head file must fail
    /// the collection instead of returning `Ok` with a silently missing row.
    #[test]
    fn parser_panic_on_non_head_fails_collection() {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let files = red_paths(12);
            let victim = files[7].clone();
            let mut indexer = memory_indexer();
            let rx = WorkerPool::new(4)
                .process_parsing(files, None, move |path| {
                    if path == victim {
                        panic!("synthetic parser panic");
                    }
                    Ok(synthetic_job(path))
                })
                .unwrap();
            let result = collect_results(&mut indexer, rx, true).map_err(|e| e.to_string());
            let rows: i64 = indexer
                .storage()
                .get_connection()
                .query_row("SELECT COUNT(*) FROM project_files", [], |r| r.get(0))
                .unwrap();
            let _ = done_tx.send((result.map(|s| s.files_indexed), rows));
        });
        let (result, rows) = done_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("collection must return within 20 s");
        let err = match result {
            Ok(n) => panic!("expected Err, got Ok({n}) with {rows} project_files rows"),
            Err(e) => e,
        };
        assert!(
            err.contains("src/f07.rs") && err.contains("synthetic parser panic"),
            "error must name the path and payload: {err}"
        );
    }

    /// B7 / F-0135-02: unborn HEAD (init without commit) also DELETEs head_hash.
    #[test]
    fn store_index_metadata_deletes_head_hash_when_head_unborn() {
        let dir = tempfile::tempdir().expect("tempdir");
        gix::init(dir.path()).expect("gix::init");

        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'stale_unborn')",
            [],
        )
        .unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let repo_path =
            Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 temp path");
        let mut indexer = ProjectIndexer::new(storage, repo_path, Config::default());

        store_index_metadata(&mut indexer).expect("store_index_metadata");

        let count: i64 = indexer
            .storage()
            .get_connection()
            .query_row(
                "SELECT COUNT(*) FROM index_metadata WHERE key = 'head_hash'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            count, 0,
            "unborn HEAD (hash=None) must DELETE prior head_hash"
        );
    }

    // ---- 0619: GREEN, bounds and failure tests -----------------------------

    use crate::index::reorder::{AdmissionSnapshot, PER_FILE_OVERHEAD_BYTES, ReorderBounds};
    use crate::index::worker_pool::Fault;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    const DEADLINE: Duration = Duration::from_secs(20);
    const PARK_WAIT: Duration = Duration::from_secs(5);

    /// Runs `subject` on its own thread; fails the test if it does not
    /// return within 20 s (a hang is a failure, not a stuck suite).
    fn within_deadline<T: Send + 'static>(subject: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(subject());
        });
        rx.recv_timeout(DEADLINE)
            .expect("subject must return within the 20 s deadline")
    }

    type Probe = Arc<OnceLock<Arc<crate::index::reorder::Admission>>>;

    fn snapshot(probe: &Probe) -> AdmissionSnapshot {
        probe.get().map(|a| a.snapshot()).unwrap_or_default()
    }

    /// Polls the admission snapshot until `parked == n` (5 s cap).
    fn wait_parked(probe: &Probe, n: usize) -> bool {
        let deadline = std::time::Instant::now() + PARK_WAIT;
        while std::time::Instant::now() < deadline {
            if snapshot(probe).parked == n {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    /// Generated multi-language tree: `n` files, two top-level functions
    /// each. Returns relative path → expected symbol count.
    fn write_tree(
        root: &std::path::Path,
        n: usize,
        variant: &str,
    ) -> std::collections::BTreeMap<String, usize> {
        let mut expected = std::collections::BTreeMap::new();
        for i in 0..n {
            let (ext, body) = match i % 4 {
                0 => (
                    "rs",
                    format!(
                        "pub fn alpha_{i}() -> u32 {{ 1 }}\n\npub fn beta_{i}() -> u32 {{ 2 }}\n// {variant}\n"
                    ),
                ),
                1 => (
                    "py",
                    format!(
                        "def alpha_{i}():\n    return 1\n\n\ndef beta_{i}():\n    return 2\n# {variant}\n"
                    ),
                ),
                2 => (
                    "ts",
                    format!(
                        "export function alpha{i}(): number {{\n  return 1;\n}}\n\nexport function beta{i}(): number {{\n  return 2;\n}}\n// {variant}\n"
                    ),
                ),
                _ => (
                    "go",
                    format!(
                        "package p{i}\n\nfunc Alpha{i}() int {{\n\treturn 1\n}}\n\nfunc Beta{i}() int {{\n\treturn 2\n}}\n// {variant}\n"
                    ),
                ),
            };
            let rel = format!("d{}/f{i:03}.{ext}", i / 100);
            let full = root.join(&rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, body).unwrap();
            expected.insert(rel, 2);
        }
        expected
    }

    /// On-disk ledger in its own tempdir.
    fn disk_indexer(repo: &std::path::Path, db_dir: &std::path::Path) -> ProjectIndexer {
        let storage = StorageManager::init(&db_dir.join("ledger.db")).expect("storage");
        let root = Utf8PathBuf::from_path_buf(repo.to_path_buf()).expect("utf8 repo");
        ProjectIndexer::new(storage, root, Config::default())
    }

    type Inventory = (
        std::collections::BTreeSet<(String, String, Option<String>)>,
        std::collections::BTreeSet<(String, String, String, Option<i64>)>,
    );

    /// Semantic inventory (no ids, no timestamps).
    fn inventory(indexer: &ProjectIndexer) -> Inventory {
        let conn = indexer.storage().get_connection();
        let mut stmt = conn
            .prepare("SELECT file_path, parse_status, content_hash FROM project_files WHERE parse_status != 'DELETED'")
            .unwrap();
        let files = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT pf.file_path, ps.qualified_name, ps.symbol_kind, ps.line_start \
                 FROM project_symbols ps JOIN project_files pf ON pf.id = ps.file_id",
            )
            .unwrap();
        let symbols = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        (files, symbols)
    }

    fn per_file_symbol_counts(
        indexer: &ProjectIndexer,
    ) -> std::collections::BTreeMap<String, usize> {
        let conn = indexer.storage().get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT pf.file_path, COUNT(ps.id) FROM project_files pf \
                 LEFT JOIN project_symbols ps ON ps.file_id = pf.id GROUP BY pf.id",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Fixed-seed per-index delay in microseconds (xorshift; no RNG crate).
    fn shuffled_delay_us(i: usize) -> u64 {
        let mut x = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x0619;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % 1500
    }

    #[derive(Clone, Copy, Debug)]
    enum DelayPlan {
        InOrder,
        Reversed,
        Shuffled,
    }

    /// 0619 DoD-2: 9 fresh builds (workers {1, 2, 8} × three completion-order
    /// plans) of a 520-file tree (crosses the 500-row batch) give identical
    /// id → semantic-key maps, file ids in input order and the exact
    /// inventory, and the arrival observer shows reordering happened.
    #[test]
    fn full_index_ids_stable_across_workers_and_permutations() {
        within_deadline_long(|| {
            let repo = tempfile::tempdir().unwrap();
            let expected_counts = write_tree(repo.path(), 520, "v1");
            let mut reference: Option<(FileIds, SymbolKeys)> = None;
            let mut arrival_orders: Vec<Vec<u64>> = Vec::new();
            for workers in [1usize, 2, 8] {
                for plan in [DelayPlan::InOrder, DelayPlan::Reversed, DelayPlan::Shuffled] {
                    let db = tempfile::tempdir().unwrap();
                    let mut indexer = disk_indexer(repo.path(), db.path());
                    let input = super::super::discovery::discover_files(&indexer).unwrap();
                    let position: std::collections::HashMap<Utf8PathBuf, usize> = input
                        .iter()
                        .cloned()
                        .enumerate()
                        .map(|(i, p)| (p, i))
                        .collect();
                    let arrivals = Arc::new(Mutex::new(Vec::new()));
                    let arrivals_in = arrivals.clone();
                    let before_parse: crate::index::worker_pool::BeforeParse =
                        Arc::new(move |path: &camino::Utf8Path| {
                            let i = position.get(path).copied().unwrap_or(0);
                            let us = match plan {
                                DelayPlan::InOrder => 0,
                                DelayPlan::Reversed => (64usize.saturating_sub(i) as u64) * 150,
                                DelayPlan::Shuffled => shuffled_delay_us(i),
                            };
                            if us > 0 {
                                std::thread::sleep(Duration::from_micros(us));
                            }
                        });
                    let stats = full_index_with(
                        &mut indexer,
                        IndexRunOpts {
                            workers,
                            parse: ParseOptions {
                                before_parse: Some(before_parse),
                                on_arrival: Some(Arc::new(move |seq| {
                                    arrivals_in.lock().unwrap().push(seq);
                                })),
                                ..ParseOptions::default()
                            },
                        },
                    )
                    .unwrap_or_else(|e| panic!("workers={workers} {plan:?}: {e}"));
                    assert_eq!(stats.files_indexed, 520, "workers={workers} {plan:?}");
                    assert_eq!(stats.symbols_indexed, 1040, "workers={workers} {plan:?}");
                    assert_eq!(stats.parse_failures, 0);
                    assert_eq!(
                        per_file_symbol_counts(&indexer),
                        expected_counts,
                        "exact inventory, workers={workers} {plan:?}"
                    );
                    let maps = id_maps(&indexer);
                    let in_input_order: FileIds = input
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let rel = p
                                .strip_prefix(&indexer.repo_path)
                                .unwrap()
                                .as_str()
                                .replace('\\', "/");
                            (i as i64 + 1, rel)
                        })
                        .collect();
                    assert_eq!(
                        maps.0, in_input_order,
                        "file ids follow input order, workers={workers} {plan:?}"
                    );
                    match &reference {
                        None => reference = Some(maps),
                        Some(r) => {
                            assert_eq!(&maps, r, "id maps differ, workers={workers} {plan:?}")
                        }
                    }
                    arrival_orders.push(arrivals.lock().unwrap().clone());
                }
            }
            let distinct: std::collections::BTreeSet<&Vec<u64>> = arrival_orders.iter().collect();
            assert!(
                distinct.len() >= 2,
                "builds must exercise at least two arrival orders"
            );
            assert!(
                arrival_orders
                    .iter()
                    .any(|o| o.windows(2).any(|w| w[0] > w[1])),
                "at least one build must see out-of-order arrival"
            );
        });
    }

    /// Like [`within_deadline`] for the multi-build tests (debug parsing of
    /// thousands of files): 300 s.
    fn within_deadline_long<T: Send + 'static>(subject: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(subject());
        });
        rx.recv_timeout(Duration::from_secs(300))
            .expect("subject must return within 300 s")
    }

    /// 0619: the Java overload collision keeps one row with the later span,
    /// and that row gets the same id at every worker count.
    #[test]
    fn same_file_overload_collision_stable_across_workers() {
        within_deadline_long(|| {
            let repo = tempfile::tempdir().unwrap();
            write_tree(repo.path(), 24, "fill");
            let java = "package com.example;\n\npublic class Store {\n    public void save(int a) {\n    }\n\n    public void save(String b) {\n    }\n}\n";
            fs::create_dir_all(repo.path().join("java")).unwrap();
            fs::write(repo.path().join("java/Store.java"), java).unwrap();
            let mut seen = Vec::new();
            for workers in [1usize, 2, 8] {
                let db = tempfile::tempdir().unwrap();
                let mut indexer = disk_indexer(repo.path(), db.path());
                full_index_with(
                    &mut indexer,
                    IndexRunOpts {
                        workers,
                        ..IndexRunOpts::default()
                    },
                )
                .expect("index");
                let rows: Vec<(i64, i64)> = {
                    let conn = indexer.storage().get_connection();
                    let mut stmt = conn
                        .prepare(
                            "SELECT ps.id, ps.line_start FROM project_symbols ps \
                             JOIN project_files pf ON pf.id = ps.file_id \
                             WHERE pf.file_path = 'java/Store.java' AND ps.symbol_name = 'save'",
                        )
                        .unwrap();
                    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                        .unwrap()
                        .collect::<Result<_, _>>()
                        .unwrap()
                };
                assert_eq!(
                    rows.len(),
                    1,
                    "overloads collapse to one row (workers={workers})"
                );
                assert_eq!(rows[0].1, 7, "the later span is kept (workers={workers})");
                seen.push(rows[0].0);
            }
            assert!(
                seen.windows(2).all(|w| w[0] == w[1]),
                "same id at every worker count: {seen:?}"
            );
        });
    }

    /// Synthetic 12/40/520-path runs through `process_parsing_with`.
    struct SyntheticRun {
        result: std::result::Result<super::super::IndexStats, String>,
        files: FileIds,
        live_workers: usize,
        held_snapshot: Option<AdmissionSnapshot>,
        final_snapshot: AdmissionSnapshot,
    }

    /// Holds the head (seq 0) in `before_parse` until `hold_until_parked`
    /// peers are parked, records the snapshot, then releases it.
    fn synthetic_run(
        paths: Vec<Utf8PathBuf>,
        workers: usize,
        bounds: ReorderBounds,
        hold_until_parked: Option<usize>,
        fault: Option<(u64, Fault)>,
        prepare: impl FnOnce(&ProjectIndexer) + Send + 'static,
        parser: impl Fn(&camino::Utf8Path) -> Result<ParsedFileJob> + Send + Sync + 'static,
    ) -> SyntheticRun {
        within_deadline(move || {
            let probe: Probe = Arc::new(OnceLock::new());
            let live = Arc::new(AtomicUsize::new(0));
            let held = Arc::new(Mutex::new(None));
            let head = paths.first().cloned();
            let before_parse: Option<crate::index::worker_pool::BeforeParse> = hold_until_parked
                .map(|n| {
                    let probe = probe.clone();
                    let held = held.clone();
                    let hook: crate::index::worker_pool::BeforeParse =
                        Arc::new(move |path: &camino::Utf8Path| {
                            if Some(path) == head.as_deref() {
                                let parked = wait_parked(&probe, n);
                                *held.lock().unwrap() = Some((parked, snapshot(&probe)));
                            }
                        });
                    hook
                });
            let mut indexer = memory_indexer();
            prepare(&indexer);
            let stream = WorkerPool::new(workers)
                .process_parsing_with(
                    paths,
                    None,
                    parser,
                    ParseOptions {
                        bounds,
                        before_parse,
                        fault,
                        admission_probe: Some(probe.clone()),
                        live_workers: Some(live.clone()),
                        on_arrival: None,
                    },
                )
                .unwrap();
            let result = collect_results(&mut indexer, stream, true).map_err(|e| e.to_string());
            let held_value = *held.lock().unwrap();
            let held_snapshot = held_value.map(|(parked, snap)| {
                assert!(parked, "peers must park while the head is held: {snap:?}");
                snap
            });
            SyntheticRun {
                result,
                files: id_maps(&indexer).0,
                live_workers: live.load(Ordering::SeqCst),
                held_snapshot,
                final_snapshot: snapshot(&probe),
            }
        })
    }

    fn window(files: u64) -> ReorderBounds {
        ReorderBounds {
            files,
            ..ReorderBounds::default()
        }
    }

    /// 0619 DoD-4: a slow first file holds at most the window, then the run
    /// completes with the same ids as a single-worker build.
    #[test]
    fn slow_first_job_is_bounded_by_the_window() {
        let held = synthetic_run(
            red_paths(40),
            4,
            window(8),
            Some(3),
            None,
            |_| {},
            |p| Ok(synthetic_job(p)),
        );
        let snap = held.held_snapshot.expect("head was held");
        assert!(
            snap.taken <= 8,
            "taken {} must stay within the window of 8",
            snap.taken
        );
        assert_eq!(held.result.as_ref().map(|s| s.files_indexed).ok(), Some(40));
        let single = synthetic_run(
            red_paths(40),
            1,
            window(8),
            None,
            None,
            |_| {},
            |p| Ok(synthetic_job(p)),
        );
        assert_eq!(held.files, single.files, "ids match a workers=1 build");
        assert_eq!(held.live_workers, 0, "all workers joined");
    }

    /// Parser that keeps the on-disk content (so the settled charge stays
    /// near the file size).
    fn content_parser(
        root: Utf8PathBuf,
    ) -> impl Fn(&camino::Utf8Path) -> Result<ParsedFileJob> + Send + Sync + 'static {
        move |path: &camino::Utf8Path| {
            let content = fs::read_to_string(path).into_diagnostic()?;
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(path)
                .as_str()
                .replace('\\', "/");
            let mut job = synthetic_job(camino::Utf8Path::new(&format!("/repo/{rel}")));
            job.content = Some(Arc::from(content));
            Ok(job)
        }
    }

    fn write_sized(root: &std::path::Path, sizes: &[usize]) -> Vec<Utf8PathBuf> {
        sizes
            .iter()
            .enumerate()
            .map(|(i, size)| {
                let path = root.join(format!("big{i:02}.rs"));
                let line = "// padding padding padding padding padding padding padding\n";
                let mut body = String::with_capacity(size + line.len());
                while body.len() < *size {
                    body.push_str(line);
                }
                body.truncate(*size);
                fs::write(&path, body).unwrap();
                Utf8PathBuf::from_path_buf(path).unwrap()
            })
            .collect()
    }

    /// 0619 DoD-4: byte credit stops admission before the file window does,
    /// and high-water bytes stay within the §3.2 bound.
    #[test]
    fn byte_credit_throttles_admission_while_head_is_held() {
        const KIB: usize = 1024;
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let paths = write_sized(dir.path(), &[600 * KIB; 40]);
        let bounds = ReorderBounds {
            files: 64,
            bytes: 1024 * 1024,
        };
        let run = synthetic_run(
            paths,
            4,
            bounds,
            Some(3),
            None,
            |_| {},
            content_parser(root),
        );
        let snap = run.held_snapshot.expect("head was held");
        assert!(
            snap.taken <= 3,
            "byte credit must stop admission: taken {}",
            snap.taken
        );
        assert_eq!(run.result.as_ref().map(|s| s.files_indexed).ok(), Some(40));
        assert_eq!(run.files.len(), 40);
        // Settled charge: content + path + 2 symbols + overhead; reservation:
        // file + overhead. 8 KiB covers the path and symbol estimate.
        let max_charge = (600 * KIB) as u64 + PER_FILE_OVERHEAD_BYTES + 8 * KIB as u64;
        let bound = 1024 * 1024 + 4 * max_charge;
        let probe_high = run.final_snapshot.high_water_bytes;
        assert!(
            probe_high <= bound,
            "high water {probe_high} exceeds bound {bound}"
        );
        assert_eq!(run.live_workers, 0);
    }

    /// 0619 DoD-4 (Codex round 1, P2): tiny files whose parse yields many
    /// bindings with long owned strings (a grouped import copying one long
    /// module path) must be charged for those strings, so admission stops at
    /// the byte budget while the head is held, well before the file window.
    #[test]
    fn binding_strings_count_against_byte_credit_while_head_is_held() {
        const KIB: usize = 1024;
        const BINDINGS: usize = 400;
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let paths = write_sized(dir.path(), &[64; 40]);
        let budget: u64 = 1024 * 1024;
        let bounds = ReorderBounds {
            files: 64,
            bytes: budget,
        };
        let inner = content_parser(root);
        let module = format!("crate::{}", "generated_module_segment::".repeat(80));
        let parser = move |path: &camino::Utf8Path| {
            let mut job = inner(path)?;
            job.bindings = (0..BINDINGS)
                .map(|i| crate::index::bindings::FileBinding {
                    bound_name: format!("item_{i:04}"),
                    source_path: format!("{module}item_{i:04}"),
                    binding_kind: "use".to_string(),
                    is_enumerable: true,
                    is_local: true,
                })
                .collect();
            Ok(job)
        };
        let run = synthetic_run(paths, 4, bounds, Some(3), None, |_| {}, parser);
        let snap = run.held_snapshot.expect("head was held");
        // Each settled result owns about BINDINGS * 2 KiB of strings, so the
        // head plus at most one in-flight file per peer fits before the budget
        // closes. Without the string charge ~28 files are admitted.
        assert!(
            snap.taken <= 1 + 3 + 1,
            "binding strings must stop admission at the byte budget: taken {}",
            snap.taken
        );
        assert!(
            snap.outstanding_bytes >= budget,
            "admission closed by bytes: outstanding {} < budget {budget}",
            snap.outstanding_bytes
        );
        assert!(
            snap.outstanding_bytes >= 2 * (BINDINGS * 2 * KIB) as u64,
            "settled charges include binding strings: outstanding {}",
            snap.outstanding_bytes
        );
        assert_eq!(run.result.as_ref().map(|s| s.files_indexed).ok(), Some(40));
        assert_eq!(run.files.len(), 40);
        assert_eq!(run.live_workers, 0);
    }

    /// 0619 DoD-4: a file larger than the whole byte budget is never refused,
    /// at the head or behind it.
    #[test]
    fn oversized_files_complete() {
        const MIB: usize = 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let mut sizes = vec![4096; 12];
        sizes[0] = 3 * MIB;
        sizes[5] = 3 * MIB;
        let paths = write_sized(dir.path(), &sizes);
        let bounds = ReorderBounds {
            files: 64,
            bytes: MIB as u64,
        };
        let run = synthetic_run(paths, 4, bounds, None, None, |_| {}, content_parser(root));
        assert_eq!(run.result.as_ref().map(|s| s.files_indexed).ok(), Some(12));
        assert_eq!(run.live_workers, 0);
    }

    fn assert_fault_err(run: &SyntheticRun, path: &str, reason: &str) {
        let err = run
            .result
            .as_ref()
            .expect_err("a worker failure must return Err");
        assert!(
            err.contains("index worker failed on") && err.contains(path) && err.contains(reason),
            "error must name the path and reason: {err}"
        );
        assert_eq!(run.live_workers, 0, "all workers joined");
    }

    /// 0619 DoD-5: faults on the head with every peer parked return `Err`
    /// within the deadline and join all workers.
    #[test]
    fn head_faults_with_parked_peers_fail_without_hanging() {
        for (fault, reason) in [
            (Fault::PanicInParser, "injected parser panic"),
            (Fault::PanicAfterTake, "worker exited without a result"),
            (Fault::DropWithoutSend, "worker exited without a result"),
        ] {
            let run = synthetic_run(
                red_paths(12),
                4,
                window(4),
                Some(3),
                Some((0, fault)),
                |_| {},
                |p| Ok(synthetic_job(p)),
            );
            assert!(run.held_snapshot.is_some(), "{fault:?}: head was held");
            assert_fault_err(&run, "src/f00.rs", reason);
        }
    }

    /// 0619 DoD-5 (Codex rounds 1-2, P3): every fault kind behind an
    /// outstanding predecessor fails on arrival. Seq 0 is held in
    /// `before_parse` until the collector has returned and closed admission,
    /// so the fatal seq 3 result crosses a real gap; only then is seq 0
    /// released and joined.
    #[test]
    fn non_head_panic_fails_without_hanging() {
        for (fault, reason) in [
            (Fault::PanicInParser, "injected parser panic"),
            (Fault::PanicAfterTake, "worker exited without a result"),
            (Fault::DropWithoutSend, "worker exited without a result"),
        ] {
            non_head_fault_crosses_a_gap(fault, reason);
        }
    }

    fn non_head_fault_crosses_a_gap(fault: Fault, reason: &str) {
        let (result, observed, files, live_workers) = within_deadline(move || {
            let probe: Probe = Arc::new(OnceLock::new());
            let live = Arc::new(AtomicUsize::new(0));
            let observed = Arc::new(Mutex::new(None));
            let paths = red_paths(12);
            let head = paths[0].clone();
            let hook: crate::index::worker_pool::BeforeParse = {
                let probe = probe.clone();
                let observed = observed.clone();
                Arc::new(move |path: &camino::Utf8Path| {
                    if path != head.as_path() {
                        return;
                    }
                    let deadline = std::time::Instant::now() + PARK_WAIT;
                    let mut snap = snapshot(&probe);
                    while !snap.closed && std::time::Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(1));
                        snap = snapshot(&probe);
                    }
                    *observed.lock().unwrap() = Some(snap);
                })
            };
            let mut indexer = memory_indexer();
            let stream = WorkerPool::new(4)
                .process_parsing_with(
                    paths,
                    None,
                    |p| Ok(synthetic_job(p)),
                    ParseOptions {
                        bounds: window(8),
                        before_parse: Some(hook),
                        fault: Some((3, fault)),
                        admission_probe: Some(probe.clone()),
                        live_workers: Some(live.clone()),
                        on_arrival: None,
                    },
                )
                .unwrap();
            let result = collect_results(&mut indexer, stream, true).map_err(|e| e.to_string());
            let observed = *observed.lock().unwrap();
            (
                result,
                observed,
                id_maps(&indexer).0,
                live.load(Ordering::SeqCst),
            )
        });
        let err = result.expect_err("a non-head fault must return Err");
        assert!(err.contains("src/f03.rs"), "{fault:?}: {err}");
        assert!(err.contains(reason), "{fault:?}: {err}");
        let snap = observed.expect("head hook ran");
        assert!(
            snap.closed,
            "{fault:?}: admission must close while seq 0 is still held: {snap:?}"
        );
        assert!(
            snap.taken >= 4,
            "{fault:?}: seq 3 was taken behind the held head"
        );
        assert!(
            files.is_empty(),
            "{fault:?}: nothing after the gap is written"
        );
        assert_eq!(live_workers, 0, "{fault:?}: all workers joined");
    }

    /// 0619 DoD-5: a batch write error returns `Err` and joins the workers.
    #[test]
    fn batch_write_error_fails_and_joins_workers() {
        let run = synthetic_run(
            red_paths(520),
            4,
            window(8),
            None,
            None,
            |indexer| {
                indexer
                    .storage()
                    .get_connection()
                    .execute_batch(
                        "CREATE TRIGGER inject_batch_failure BEFORE INSERT ON project_files \
                         BEGIN SELECT RAISE(ABORT, 'injected batch failure'); END;",
                    )
                    .unwrap();
            },
            |p| Ok(synthetic_job(p)),
        );
        let err = run.result.as_ref().expect_err("batch error must surface");
        assert!(err.contains("injected batch failure"), "{err}");
        assert_eq!(run.live_workers, 0, "all workers joined");
        assert!(run.files.is_empty(), "the failed batch rolled back");
    }

    /// 0619 DoD-5: the channel ends with a gap → "results missing" error,
    /// and nothing after the gap is written.
    #[test]
    fn channel_disconnect_with_gap_reports_missing_results() {
        let err = within_deadline(|| {
            let (tx, rx) = crossbeam::channel::unbounded();
            let stream = ParseStream::from_channel(rx, 4);
            for seq in [0u64, 1, 3] {
                let path = Utf8PathBuf::from(format!("/repo/src/f{seq:02}.rs"));
                tx.send(SeqMsg {
                    seq,
                    outcome: SeqOutcome::Parsed(Box::new(synthetic_job(&path))),
                    path,
                })
                .unwrap();
            }
            drop(tx);
            let mut indexer = memory_indexer();
            let result = collect_results(&mut indexer, stream, true)
                .map(|_| ())
                .map_err(|e| e.to_string());
            (result, id_maps(&indexer).0)
        });
        assert_eq!(
            err.0,
            Err("index worker pool ended with 1 of 4 results missing".to_string())
        );
        assert!(
            err.1.iter().all(|(_, p)| p != "src/f03.rs"),
            "seq 3 is never written"
        );
    }

    /// After an aborted index the freshness keys stay as they were. The
    /// committed batch changed symbols, so the call graph generation is new.
    fn assert_only_call_graph_generation_changed(
        before: &[(String, String)],
        after: &[(String, String)],
    ) {
        let split = |rows: &[(String, String)]| -> (Vec<_>, Vec<_>) {
            rows.iter()
                .cloned()
                .partition(|(key, _)| key == "call_graph_generation")
        };
        let (generation_before, rest_before) = split(before);
        let (generation_after, rest_after) = split(after);
        assert_eq!(rest_after, rest_before, "index_metadata untouched");
        assert_eq!(generation_after.len(), 1);
        assert_ne!(generation_after, generation_before);
    }

    fn metadata_snapshot(indexer: &ProjectIndexer) -> Vec<(String, String)> {
        let conn = indexer.storage().get_connection();
        let mut stmt = conn
            .prepare("SELECT key, value FROM index_metadata ORDER BY key")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn count(indexer: &ProjectIndexer, table: &str) -> i64 {
        indexer
            .storage()
            .get_connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    fn fault_opts(at: u64) -> IndexRunOpts {
        IndexRunOpts {
            workers: 1,
            parse: ParseOptions {
                fault: Some((at, Fault::DropWithoutSend)),
                ..ParseOptions::default()
            },
        }
    }

    fn content_hashes(
        indexer: &ProjectIndexer,
    ) -> std::collections::BTreeMap<String, Option<String>> {
        inventory(indexer)
            .0
            .into_iter()
            .map(|(path, _, hash)| (path, hash))
            .collect()
    }

    fn clean_inventory(repo: &std::path::Path) -> Inventory {
        let db = tempfile::tempdir().unwrap();
        let mut indexer = disk_indexer(repo, db.path());
        full_index(&mut indexer).expect("clean build");
        inventory(&indexer)
    }

    /// 0619 DoD-5: a full build that fails after batch 1 committed keeps the
    /// pre-existing partial state (500 rows, prior metadata, drift reports
    /// the rest, derived tables cleared), and a retry converges.
    #[test]
    fn full_index_failure_after_committed_batch_then_retry_converges() {
        within_deadline_long(|| {
            let repo = tempfile::tempdir().unwrap();
            write_tree(repo.path(), 700, "v1");
            let db = tempfile::tempdir().unwrap();
            let mut indexer = disk_indexer(repo.path(), db.path());
            full_index(&mut indexer).expect("good build");
            {
                let conn = indexer.storage().get_connection();
                let (sym, file): (i64, i64) = conn
                    .query_row("SELECT id, file_id FROM project_symbols LIMIT 1", [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .unwrap();
                conn.execute(
                    "INSERT INTO api_routes (method, path_pattern, handler_symbol_id, handler_file_id, framework, last_indexed_at) \
                     VALUES ('GET', '/x', ?1, ?2, 'axum', 'now')",
                    [sym, file],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_file_id, last_indexed_at) VALUES (?1, ?2, ?2, 'now')",
                    [sym, file],
                )
                .unwrap();
            }
            let metadata = metadata_snapshot(&indexer);

            let err = full_index_with(&mut indexer, fault_opts(600))
                .expect_err("fault must fail the build");
            assert!(
                err.to_string().contains("worker exited without a result"),
                "{err}"
            );
            assert_eq!(
                count(&indexer, "project_files"),
                500,
                "batch 1 committed, nothing after"
            );
            assert_only_call_graph_generation_changed(&metadata, &metadata_snapshot(&indexer));
            assert_eq!(
                check_status(&indexer).unwrap().stale_files,
                200,
                "drift reports the gap"
            );
            assert_eq!(count(&indexer, "api_routes"), 0);
            assert_eq!(count(&indexer, "test_mapping"), 0);

            full_index(&mut indexer).expect("retry");
            assert_eq!(inventory(&indexer), clean_inventory(repo.path()));
        });
    }

    /// 0619 DoD-5: the incremental path fails the same way and a plain retry
    /// converges on a clean build of the modified tree.
    #[test]
    fn incremental_index_failure_after_committed_batch_then_retry_converges() {
        within_deadline_long(|| {
            let repo = tempfile::tempdir().unwrap();
            write_tree(repo.path(), 700, "v1");
            // Codex round 2 (P2): a file of the discarded batch (inputs
            // 500..600) that carries a binding, reverted to this content
            // before the retry.
            let reverted = "d5/f540.rs";
            let reverted_v1 = "use std::collections::HashMap;\n\npub fn alpha_540() -> u32 { 1 }\n\npub fn beta_540(m: &HashMap<u32, u32>) -> usize { m.len() }\n// v1\n";
            fs::write(repo.path().join(reverted), reverted_v1).unwrap();
            let db = tempfile::tempdir().unwrap();
            let mut indexer = disk_indexer(repo.path(), db.path());
            full_index(&mut indexer).expect("good build");
            let v1_hashes = content_hashes(&indexer);
            let v1_symbols = per_file_symbol_counts(&indexer);
            let v1_bindings = binding_count(&indexer, reverted);
            assert!(v1_bindings > 0, "fixture: {reverted} has a binding");
            write_tree(repo.path(), 700, "v2");
            let v2_hashes = clean_inventory(repo.path())
                .0
                .into_iter()
                .map(|(path, _, hash)| (path, hash))
                .collect::<std::collections::BTreeMap<_, _>>();
            // Incremental input order is the walker order; every file changed.
            let order: Vec<String> = super::super::discovery::discover_files(&indexer)
                .unwrap()
                .iter()
                .map(|p| {
                    p.strip_prefix(&indexer.repo_path)
                        .unwrap_or(p)
                        .as_str()
                        .replace('\\', "/")
                })
                .collect();
            assert_eq!(order.len(), 700);
            let reverted_pos = order.iter().position(|p| p == reverted).unwrap();
            assert!(
                (500..600).contains(&reverted_pos),
                "fixture: {reverted} is in the discarded batch (input {reverted_pos})"
            );
            let metadata = metadata_snapshot(&indexer);

            let err =
                incremental_index_with(&mut indexer, fault_opts(600)).expect_err("fault must fail");
            assert!(
                err.to_string().contains("worker exited without a result"),
                "{err}"
            );
            // Codex round 1 (P2): prove batch 1 committed and nothing after.
            let after = content_hashes(&indexer);
            let (updated, stale): (Vec<&String>, Vec<&String>) = order
                .iter()
                .partition(|path| after.get(*path) == v2_hashes.get(*path));
            assert_eq!(updated.len(), 500, "batch 1 (500 files) committed");
            assert_eq!(stale.len(), 200, "the remaining 200 files are stale");
            assert_eq!(
                updated,
                order.iter().take(500).collect::<Vec<_>>(),
                "the committed batch is the first 500 inputs"
            );
            for path in &stale {
                assert_eq!(
                    after.get(*path),
                    v1_hashes.get(*path),
                    "{path} keeps its v1 hash"
                );
                assert_ne!(v1_hashes.get(*path), v2_hashes.get(*path));
            }
            // Codex round 2 (P2): an aborted batch must not strip the rows of
            // files whose replacement was discarded.
            let after_symbols = per_file_symbol_counts(&indexer);
            let stripped: Vec<&&String> = stale
                .iter()
                .filter(|path| after_symbols.get(**path) != v1_symbols.get(**path))
                .collect();
            assert!(
                stripped.is_empty(),
                "{} stale files lost their indexed symbols, e.g. {:?}",
                stripped.len(),
                stripped.first()
            );
            assert_eq!(
                binding_count(&indexer, reverted),
                v1_bindings,
                "{reverted} keeps its bindings after the abort"
            );
            assert_only_call_graph_generation_changed(&metadata, &metadata_snapshot(&indexer));
            assert_eq!(
                check_status(&indexer).unwrap().stale_files,
                200,
                "drift reports the gap"
            );

            // The user reverts one discarded file to its indexed content: its
            // hash matches again, so the retry does not re-select it.
            fs::write(repo.path().join(reverted), reverted_v1).unwrap();
            incremental_index(&mut indexer).expect("retry");
            assert_eq!(
                per_file_symbol_counts(&indexer).get(reverted),
                v1_symbols.get(reverted),
                "{reverted} has its symbols after the retry"
            );
            assert_eq!(
                binding_count(&indexer, reverted),
                v1_bindings,
                "{reverted} has its bindings after the retry"
            );
            assert_eq!(inventory(&indexer), clean_inventory(repo.path()));
        });
    }

    fn binding_count(indexer: &ProjectIndexer, path: &str) -> i64 {
        indexer
            .storage()
            .get_connection()
            .query_row(
                "SELECT COUNT(*) FROM file_bindings fb JOIN project_files pf ON pf.id = fb.file_id \
                 WHERE pf.file_path = ?1",
                [path],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Shape of a dependent-delete fixture (Codex round 3).
    #[derive(Clone, Copy)]
    struct DeleteShape {
        files: usize,
        symbols_per_file: usize,
        edges: usize,
        changed_every: usize,
    }

    const CODEX_SHAPE: DeleteShape = DeleteShape {
        files: 5_000,
        symbols_per_file: 10,
        edges: 250_000,
        changed_every: 10,
    };

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn delete_fixture_file(path: String) -> ProjectFile {
        ProjectFile {
            id: None,
            file_path: path,
            language: Some("Rust".to_string()),
            content_hash: Some("h".to_string()),
            git_blob_oid: None,
            file_size: Some(10),
            mtime_ns: None,
            parser_version: "1".to_string(),
            parse_status: "OK".to_string(),
            last_indexed_at: "now".to_string(),
        }
    }

    /// On-disk ledger with `files` files, `symbols_per_file` symbols each,
    /// `edges` structural edges between random symbols, and (for the
    /// equivalence check) rows in `test_mapping`, `api_routes` and
    /// `file_bindings`. Deterministic. Returns the storage and the changed
    /// paths (every `changed_every`-th file).
    fn delete_fixture(dir: &std::path::Path, shape: DeleteShape) -> (StorageManager, Vec<String>) {
        let mut storage = StorageManager::init(&dir.join("ledger.db")).expect("storage");
        let mut symbol_ids: Vec<(i64, i64)> = Vec::new();
        {
            let conn = storage.get_connection_mut();
            let tx = conn.unchecked_transaction().unwrap();
            for f in 0..shape.files {
                row_helpers::insert_file_row(&tx, &delete_fixture_file(format!("src/m{f:05}.rs")))
                    .unwrap();
                let file_id = tx.last_insert_rowid();
                for k in 0..shape.symbols_per_file {
                    row_helpers::insert_symbol_row(
                        &tx,
                        &red_symbol(format!("m{f:05}::s{k}"), &format!("s{k}"), k as i32 + 1),
                        file_id,
                    )
                    .unwrap();
                    symbol_ids.push((tx.last_insert_rowid(), file_id));
                }
                if f % 7 == 0 {
                    row_helpers::replace_file_bindings(
                        &tx,
                        file_id,
                        &[crate::index::bindings::FileBinding {
                            bound_name: "HashMap".to_string(),
                            source_path: "std::collections::HashMap".to_string(),
                            binding_kind: "use".to_string(),
                            is_enumerable: true,
                            is_local: false,
                        }],
                    )
                    .unwrap();
                }
            }
            let mut rng = 0x0619_u64;
            {
                let mut edge = tx
                    .prepare(
                        "INSERT OR IGNORE INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) \
                         VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
                    )
                    .unwrap();
                for _ in 0..shape.edges {
                    let (a, af) = symbol_ids[(xorshift(&mut rng) as usize) % symbol_ids.len()];
                    let (b, bf) = symbol_ids[(xorshift(&mut rng) as usize) % symbol_ids.len()];
                    edge.execute([a, af, b, bf]).unwrap();
                }
                let mut mapping = tx
                    .prepare(
                        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, last_indexed_at) \
                         VALUES (?1, ?2, ?3, ?4, 'now')",
                    )
                    .unwrap();
                let mut route = tx
                    .prepare(
                        "INSERT INTO api_routes (method, path_pattern, handler_symbol_id, handler_file_id, framework, last_indexed_at) \
                         VALUES ('GET', ?1, ?2, ?3, 'axum', 'now')",
                    )
                    .unwrap();
                for i in 0..(shape.files / 2) {
                    let (a, af) = symbol_ids[(xorshift(&mut rng) as usize) % symbol_ids.len()];
                    let (b, bf) = symbol_ids[(xorshift(&mut rng) as usize) % symbol_ids.len()];
                    mapping.execute([a, af, b, bf]).unwrap();
                    route
                        .execute(rusqlite::params![format!("/r{i}"), a, af])
                        .unwrap();
                }
            }
            // Rows tied to a changed file (file 0) only through a file
            // column, so the file-column deletes are exercised with data:
            // an edge with a NULL callee symbol, an edge whose caller symbol
            // belongs to an unchanged file (1) but whose caller_file_id is
            // file 0, a mapping with a NULL tested symbol, and a route with a
            // NULL handler symbol.
            let (changed_file, unchanged_file) =
                (symbol_ids[0].1, symbol_ids[shape.symbols_per_file].1);
            let unchanged_symbol = symbol_ids[shape.symbols_per_file].0;
            tx.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) \
                 VALUES (?1, ?2, NULL, ?3, 'FILE_ONLY', 'UNRESOLVED')",
                [unchanged_symbol, unchanged_file, changed_file],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) \
                 VALUES (?1, ?2, ?1, ?3, 'FILE_ONLY', 'RESOLVED')",
                [unchanged_symbol, changed_file, unchanged_file],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, last_indexed_at) \
                 VALUES (?1, ?2, NULL, ?3, 'file-only')",
                [unchanged_symbol, unchanged_file, changed_file],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO api_routes (method, path_pattern, handler_symbol_id, handler_file_id, framework, last_indexed_at) \
                 VALUES ('GET', '/file-only', NULL, ?1, 'axum', 'now')",
                [changed_file],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let changed = (0..shape.files)
            .step_by(shape.changed_every)
            .map(|f| format!("src/m{f:05}.rs"))
            .collect();
        (storage, changed)
    }

    /// Rows of the fixture that match a changed file only by a file column.
    fn file_only_rows(storage: &StorageManager) -> [i64; 3] {
        let conn = storage.get_connection();
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get(0)).unwrap();
        [
            count("SELECT COUNT(*) FROM structural_edges WHERE call_kind = 'FILE_ONLY'"),
            count("SELECT COUNT(*) FROM test_mapping WHERE last_indexed_at = 'file-only'"),
            count("SELECT COUNT(*) FROM api_routes WHERE path_pattern = '/file-only'"),
        ]
    }

    /// Every row id of every table a full index clears (except files).
    fn dependent_snapshot(storage: &StorageManager) -> Vec<(String, Vec<i64>)> {
        let conn = storage.get_connection();
        CLEARED_BY_FULL_INDEX
            .iter()
            .filter(|t| **t != "project_files")
            .map(|table| {
                let mut stmt = conn
                    .prepare(&format!("SELECT rowid FROM {table} ORDER BY rowid"))
                    .unwrap();
                let ids = stmt
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<std::result::Result<Vec<i64>, _>>()
                    .unwrap();
                (table.to_string(), ids)
            })
            .collect()
    }

    fn per_file_delete_in_tx(storage: &mut StorageManager, changed: &[String]) {
        let conn = storage.get_connection_mut();
        let tx = conn.unchecked_transaction().unwrap();
        for path in changed {
            row_helpers::delete_file_symbols_on(&tx, path).unwrap();
        }
        tx.commit().unwrap();
    }

    fn set_based_delete_in_tx(storage: &mut StorageManager, changed: &[String]) {
        let conn = storage.get_connection_mut();
        let tx = conn.unchecked_transaction().unwrap();
        let paths: Vec<&str> = changed.iter().map(String::as_str).collect();
        row_helpers::delete_files_index_rows_on(&tx, &paths).unwrap();
        tx.commit().unwrap();
    }

    fn assert_set_based_matches_per_file(shape: DeleteShape) {
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (mut per_file, changed) = delete_fixture(a_dir.path(), shape);
        let (mut set_based, changed_b) = delete_fixture(b_dir.path(), shape);
        assert_eq!(changed, changed_b);
        let before = dependent_snapshot(&per_file);
        assert_eq!(before, dependent_snapshot(&set_based), "identical fixtures");
        assert_eq!(
            file_only_rows(&per_file),
            [2, 1, 1],
            "file-column rows seeded"
        );
        per_file_delete_in_tx(&mut per_file, &changed);
        set_based_delete_in_tx(&mut set_based, &changed);
        assert_eq!(
            file_only_rows(&per_file),
            [0, 0, 0],
            "per-file deletes file-column rows"
        );
        assert_eq!(
            file_only_rows(&set_based),
            [0, 0, 0],
            "set-based deletes file-column rows"
        );
        let after = dependent_snapshot(&per_file);
        assert_eq!(
            after,
            dependent_snapshot(&set_based),
            "set-based delete removes exactly the per-file rows"
        );
        for table in [
            "project_symbols",
            "structural_edges",
            "test_mapping",
            "api_routes",
            "file_bindings",
        ] {
            let len = |snap: &[(String, Vec<i64>)]| {
                snap.iter()
                    .find(|(t, _)| t == table)
                    .map_or(0, |(_, ids)| ids.len())
            };
            assert!(
                len(&after) < len(&before),
                "{table}: the fixture must exercise deletes ({} -> {})",
                len(&before),
                len(&after)
            );
        }
        let temp_tables: i64 = set_based
            .get_connection()
            .query_row(
                "SELECT COUNT(*) FROM temp.sqlite_master WHERE name IN ('batch_files', 'batch_symbols')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(temp_tables, 0, "temp tables dropped");
    }

    /// Runs `write` on the fixture ledger while a second connection holds a
    /// write transaction for `hold`, then commits. Returns the result and how
    /// long `write` took.
    fn write_against_competing_writer(
        hold: Duration,
        write: impl FnOnce(&mut StorageManager, &[String]) -> Result<()>,
    ) -> (std::result::Result<(), String>, Duration) {
        let dir = tempfile::tempdir().unwrap();
        let shape = DeleteShape {
            files: 40,
            symbols_per_file: 4,
            edges: 200,
            changed_every: 4,
        };
        let (mut storage, changed) = delete_fixture(dir.path(), shape);
        let blocker = rusqlite::Connection::open(dir.path().join("ledger.db")).unwrap();
        blocker.busy_timeout(Duration::from_secs(5)).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
        blocker
            .execute(
                "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('competing_writer', '1')",
                [],
            )
            .unwrap();
        let committer = std::thread::spawn(move || {
            std::thread::sleep(hold);
            blocker.execute_batch("COMMIT;").unwrap();
        });
        let start = Instant::now();
        let result = write(&mut storage, &changed).map_err(|e| e.to_string());
        let elapsed = start.elapsed();
        committer.join().unwrap();
        (result, elapsed)
    }

    /// 0619 (Codex round 4, RED on the round-3 tree): an incremental batch
    /// whose transaction starts with reads must not fail with SQLITE_BUSY /
    /// SQLITE_BUSY_SNAPSHOT when another connection holds the WAL write lock;
    /// it waits (busy timeout 5 s) and succeeds once that writer commits.
    #[test]
    fn upsert_batch_waits_for_a_competing_writer() {
        let (result, elapsed) =
            write_against_competing_writer(Duration::from_millis(300), |storage, changed| {
                let (files, symbols, bindings) = replacement_batch(changed, 2);
                upsert_batch(storage, &files, &symbols, &bindings)
            });
        assert!(
            result.is_ok(),
            "upsert_batch must wait, not fail: {result:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(250),
            "upsert_batch must have waited for the competing writer: {elapsed:?}"
        );
    }

    /// Same for the full-index batch writer.
    #[test]
    fn insert_batch_waits_for_a_competing_writer() {
        let (result, elapsed) =
            write_against_competing_writer(Duration::from_millis(300), |storage, _| {
                let fresh: Vec<String> = (0..20).map(|i| format!("src/new{i:02}.rs")).collect();
                let (files, symbols, bindings) = replacement_batch(&fresh, 2);
                insert_batch(storage, &files, &symbols, &bindings)
            });
        assert!(
            result.is_ok(),
            "insert_batch must wait, not fail: {result:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(250),
            "insert_batch must have waited for the competing writer: {elapsed:?}"
        );
    }

    /// 0619 (Codex round 3): the set-based batch delete removes exactly the
    /// rows the per-file delete removes (small fixture; the Codex-sized run
    /// is in `batch_delete_timing_codex_shape`).
    #[test]
    fn set_based_batch_delete_matches_per_file_delete() {
        assert_set_based_matches_per_file(DeleteShape {
            files: 300,
            symbols_per_file: 10,
            edges: 15_000,
            changed_every: 10,
        });
    }

    /// Replacement payload for the changed files: same paths, 10 new symbols.
    fn replacement_batch(
        changed: &[String],
        symbols_per_file: usize,
    ) -> (
        Vec<ProjectFile>,
        Vec<Vec<ProjectSymbol>>,
        Vec<Vec<crate::index::bindings::FileBinding>>,
    ) {
        let files: Vec<ProjectFile> = changed
            .iter()
            .map(|p| delete_fixture_file(p.clone()))
            .collect();
        let symbols = changed
            .iter()
            .map(|p| {
                (0..symbols_per_file)
                    .map(|k| red_symbol(format!("{p}::n{k}"), &format!("n{k}"), k as i32 + 1))
                    .collect()
            })
            .collect();
        let bindings = changed.iter().map(|_| Vec::new()).collect();
        (files, symbols, bindings)
    }

    /// 0619 (Codex round 3) measurement, run once in release:
    /// `cargo nextest run --lib --release --run-ignored only -E 'test(batch_delete_timing_codex_shape)' --no-capture`.
    /// Codex's shape (5,000 files, 50,000 symbols, 250,000 edges, 500
    /// changed files, one incremental batch) on the bundled SQLite, timing the
    /// write transaction for: base boundaries (per-file deletes autocommitted
    /// before the batch transaction), round 2 (per-file deletes inside it),
    /// and the set-based delete inside it. Also checks equivalence at size.
    #[test]
    #[ignore = "measurement; run in release"]
    fn batch_delete_timing_codex_shape() {
        let shape = CODEX_SHAPE;

        // Base boundaries.
        let dir = tempfile::tempdir().unwrap();
        let (mut storage, changed) = delete_fixture(dir.path(), shape);
        let (files, symbols, bindings) = replacement_batch(&changed, shape.symbols_per_file);
        let mut longest_delete = Duration::ZERO;
        let deletes_start = Instant::now();
        for path in &changed {
            let t = Instant::now();
            row_helpers::delete_file_symbols(&mut storage, path).unwrap();
            longest_delete = longest_delete.max(t.elapsed());
        }
        let base_deletes = deletes_start.elapsed();
        let t = Instant::now();
        {
            let conn = storage.get_connection_mut();
            let tx = conn.unchecked_transaction().unwrap();
            upsert_batch_rows(&tx, &files, &symbols, &bindings).unwrap();
            tx.commit().unwrap();
        }
        let base_tx = t.elapsed();
        let base_after = dependent_snapshot(&storage);
        drop(storage);

        // Round 2: per-file deletes inside the batch transaction.
        let dir = tempfile::tempdir().unwrap();
        let (mut storage, _) = delete_fixture(dir.path(), shape);
        let t = Instant::now();
        {
            let conn = storage.get_connection_mut();
            let tx = conn.unchecked_transaction().unwrap();
            for path in &changed {
                row_helpers::delete_file_symbols_on(&tx, path).unwrap();
            }
            upsert_batch_rows(&tx, &files, &symbols, &bindings).unwrap();
            tx.commit().unwrap();
        }
        let round2_tx = t.elapsed();
        let round2_after = dependent_snapshot(&storage);
        drop(storage);

        // Set-based: production `upsert_batch`, three fresh fixtures.
        let mut set_runs = Vec::new();
        let mut set_after = Vec::new();
        let mut edges = 0i64;
        for _ in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let (mut storage, _) = delete_fixture(dir.path(), shape);
            let t = Instant::now();
            upsert_batch(&mut storage, &files, &symbols, &bindings).unwrap();
            set_runs.push(t.elapsed());
            let after = dependent_snapshot(&storage);
            if !set_after.is_empty() {
                assert_eq!(after, set_after, "set-based runs agree");
            }
            set_after = after;
            edges = storage
                .get_connection()
                .query_row("SELECT COUNT(*) FROM structural_edges", [], |r| r.get(0))
                .unwrap();
        }
        let median = |runs: &mut Vec<Duration>| {
            runs.sort();
            runs[runs.len() / 2]
        };
        let ms = |runs: &[Duration]| {
            runs.iter()
                .map(|d| d.as_millis().to_string())
                .collect::<Vec<_>>()
                .join("/")
        };
        let set_runs_ms = ms(&set_runs);
        let set_tx = median(&mut set_runs);

        println!(
            "0619-r3-timing profile={} files={} symbols={} edges_inserted={} changed={} \
             base: deletes_total_ms={} longest_single_delete_ms={} batch_tx_ms={} | \
             round2: batch_tx_ms={} | set_based(upsert_batch): runs_ms={} median_ms={} | \
             edges_after_set_based={}",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            shape.files,
            shape.files * shape.symbols_per_file,
            shape.edges,
            changed.len(),
            base_deletes.as_millis(),
            longest_delete.as_millis(),
            base_tx.as_millis(),
            round2_tx.as_millis(),
            set_runs_ms,
            set_tx.as_millis(),
            edges,
        );
        assert_eq!(round2_after, set_after, "set-based == round-2 final state");
        assert_eq!(base_after, set_after, "set-based == base final state");
        // Coordinator bound (D16 veto): comfortably under the 5 s SQLite
        // busy timeout; a regression toward it fails here.
        if !cfg!(debug_assertions) {
            assert!(
                set_tx < Duration::from_millis(2500),
                "set-based batch transaction median {set_tx:?} must stay under 2.5 s"
            );
        }
        assert_set_based_matches_per_file(shape);
    }

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// 0619 DoD-5: a parser `Err` stays one counted failure with the existing
    /// warning, now emitted in path order.
    #[test]
    fn parser_errors_are_counted_and_warned_in_path_order() {
        let (stats, log) = within_deadline(|| {
            let capture = Capture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::WARN)
                .finish();
            let stats = tracing::subscriber::with_default(subscriber, || {
                let mut indexer = memory_indexer();
                let stream = WorkerPool::new(4)
                    .process_parsing(red_paths(12), None, |path| {
                        if path.as_str().ends_with("f03.rs") {
                            std::thread::sleep(Duration::from_millis(50));
                            return Err(miette::miette!("bad three"));
                        }
                        if path.as_str().ends_with("f08.rs") {
                            return Err(miette::miette!("bad eight"));
                        }
                        Ok(synthetic_job(path))
                    })
                    .unwrap();
                collect_results(&mut indexer, stream, true).map_err(|e| e.to_string())
            });
            let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            (stats, log)
        });
        let stats = stats.expect("parse errors are not fatal");
        assert_eq!(stats.parse_failures, 2);
        assert_eq!(stats.files_indexed, 10);
        assert_eq!(stats.symbols_indexed, 20);
        let warnings: Vec<&str> = log
            .lines()
            .filter(|l| l.contains("Parallel index failure for"))
            .collect();
        assert_eq!(warnings.len(), 2, "{log}");
        assert!(
            warnings[0].contains("f03.rs") && warnings[0].contains("bad three"),
            "{log}"
        );
        assert!(
            warnings[1].contains("f08.rs") && warnings[1].contains("bad eight"),
            "{log}"
        );
    }
}

/// 0620: full index with CI outcome history (spec §3.7).
#[cfg(test)]
#[allow(non_snake_case)]
mod history_tests;

/// 0628: incremental deletion is one transaction (fault-injection tests).
#[cfg(test)]
mod delete_tests;
