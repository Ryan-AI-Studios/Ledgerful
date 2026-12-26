//! 0752: the part of an index step that needs no database (load, parse, extract)
//! runs on several threads. The calling thread takes the results in file order,
//! and it alone reads and writes the database and logs.
//!
//! The closure that runs on the threads takes no lock and no connection, and a
//! caller that is itself a rayon thread runs it inline, so nothing can wait for
//! a thread that waits for it.

use crate::index::content_cache::{CheckedSource, load_checked_source};
use crate::index::syntax_tree::{self, STACK_BYTES};
use crate::index::worker_pool::WorkerPool;
use miette::Result;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use tracing::debug;

/// Files per portion: the results of one portion are held at a time.
const PORTION: usize = 64;
/// Fewer files than this stay on the calling thread.
const MIN_PARALLEL: usize = 8;

#[cfg(test)]
thread_local! {
    static TEST_THREADS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Run `body` with the steps of this thread on `threads` threads.
#[cfg(test)]
pub(crate) fn with_step_threads<T>(threads: usize, body: impl FnOnce() -> T) -> T {
    let before = TEST_THREADS.replace(Some(threads));
    let result = body();
    TEST_THREADS.set(before);
    result
}

/// As many threads as the indexer parses with.
fn step_threads() -> usize {
    #[cfg(test)]
    if let Some(threads) = TEST_THREADS.get() {
        return threads;
    }
    WorkerPool::new(0).resolved_threads()
}

/// Run `per_file` on every item and give each result to `fold`, on the calling
/// thread and in the order of the items. An error of `fold` stops the step.
pub(crate) fn map_in_order<T: Sync, R: Send>(
    items: &[T],
    per_file: impl Fn(&T) -> R + Sync,
    mut fold: impl FnMut(&T, R) -> Result<()>,
) -> Result<()> {
    let threads = step_threads();
    let parallel =
        threads > 1 && items.len() >= MIN_PARALLEL && rayon::current_thread_index().is_none();
    let pool = if parallel {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .stack_size(STACK_BYTES)
            .thread_name(|index| format!("ledgerful-step-{index}"))
            .build()
            .inspect_err(|e| debug!("Index step runs on one thread: {e}"))
            .ok()
    } else {
        None
    };
    let Some(pool) = pool else {
        for item in items {
            fold(item, per_file(item))?;
        }
        return Ok(());
    };
    for portion in items.chunks(PORTION) {
        let results: Vec<R> = pool.install(|| portion.par_iter().map(&per_file).collect());
        for (item, result) in portion.iter().zip(results) {
            fold(item, result)?;
        }
    }
    Ok(())
}

/// What one file gave to a step that reads only the indexed text.
pub(crate) enum FileOutcome<T> {
    Changed,
    Unreadable(std::io::Error),
    Failed(miette::Report),
    Extracted(T),
}

/// Load the indexed text of `file_path` and extract from it.
pub(crate) fn extract_checked<T>(
    cache: Option<&HashMap<String, Arc<str>>>,
    file_path: &str,
    indexed_hash: Option<&str>,
    repo_path: &Path,
    extract: impl FnOnce(&Path, &str) -> Result<T>,
) -> FileOutcome<T> {
    match load_checked_source(cache, file_path, indexed_hash, repo_path) {
        CheckedSource::Text(content) => match extract(Path::new(file_path), content.as_ref()) {
            Ok(extracted) => FileOutcome::Extracted(extracted),
            // Not `Failed`: a later run reads it no better, so the rows of the
            // other files are still replaced.
            Err(e) if syntax_tree::is_too_deep(&e) => {
                FileOutcome::Unreadable(std::io::Error::other(e.to_string()))
            }
            Err(e) => FileOutcome::Failed(e),
        },
        CheckedSource::Changed => FileOutcome::Changed,
        CheckedSource::Unreadable(e) => FileOutcome::Unreadable(e),
    }
}

#[cfg(test)]
#[path = "parallel_steps_tests.rs"]
mod tests;
