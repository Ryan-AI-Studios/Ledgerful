use crate::semantic::SemanticDiscovery;
use crate::semantic::chunker::AstChunk;
use indicatif::ProgressBar;
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tracing::{info, warn};

use super::progress::{
    NonTtyPhaseProgress, embedding_done_progress_line, emit_semantic_progress,
    hide_semantic_progress_bars, semantic_bar_style,
};

pub(crate) type ParsedSemanticFile = (PathBuf, String, Vec<crate::semantic::chunker::AstChunk>);

#[derive(Debug, thiserror::Error)]
pub(crate) enum SemanticFileError {
    #[error("{path}: {message}")]
    Read { path: String, message: String },
    /// `content_hash` is the grain-mixed hash of the content that failed to chunk
    /// (0545), so a drop can be gated on the stored hash being stale.
    #[error("{}: {message}", file.display())]
    Chunk {
        file: PathBuf,
        content_hash: String,
        message: String,
    },
}

/// Snippets in one request to the model.
pub(crate) const SEMANTIC_EMBEDDING_BATCH_SIZE: usize = 8;

/// Read and chunk each file. A read failure is `Read`; a chunk failure is `Chunk`
/// and carries the failing content hash so the indexer can clear rows of a changed
/// file (0545, see `chunk_failures`).
pub(crate) fn parse_semantic_files(
    pool: &rayon::ThreadPool,
    files_to_process: Vec<PathBuf>,
    json: bool,
) -> Vec<Result<ParsedSemanticFile, SemanticFileError>> {
    let total = files_to_process.len();
    emit_semantic_progress(json, &format!("Semantic index: parsing 0/{total} files…"));

    let hide_bars = hide_semantic_progress_bars(json, crate::util::term::is_interactive());
    let pb_parse = ProgressBar::new(total as u64);
    if hide_bars {
        pb_parse.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    }
    pb_parse.set_style(
        semantic_bar_style(
            "  {spinner:.cyan} Parsing [{bar:40.cyan/dim}] {pos}/{len} files  {elapsed_precise}",
        )
        .progress_chars("█▓░"),
    );
    if !hide_bars {
        pb_parse.enable_steady_tick(std::time::Duration::from_millis(80));
    }

    let parse_progress = NonTtyPhaseProgress::start("parsing", total, "files", json);
    let parse_counter = Arc::clone(&parse_progress.counter);

    let parsed_files_res: Vec<Result<ParsedSemanticFile, SemanticFileError>> = pool.install(|| {
        files_to_process
            .into_par_iter()
            .map(|path| {
                let res = match crate::util::fs::read_to_string_with_encoding(&path) {
                    Ok(content) => {
                        match crate::semantic::chunker::AstChunker::chunk_file(&path, &content) {
                            Ok(chunks) => Ok((path, content, chunks)),
                            Err(e) => Err(SemanticFileError::Chunk {
                                content_hash: crate::semantic::chunker::semantic_file_content_hash(
                                    &content,
                                ),
                                file: path,
                                message: e.to_string(),
                            }),
                        }
                    }
                    Err(e) => Err(SemanticFileError::Read {
                        path: path.display().to_string(),
                        message: e.to_string(),
                    }),
                };
                pb_parse.inc(1);
                parse_counter.fetch_add(1, Ordering::Relaxed);
                res
            })
            .collect()
    });
    parse_progress.finish();
    pb_parse.finish_and_clear();
    emit_semantic_progress(
        json,
        &format!("Semantic index: parsing done {total} files…"),
    );
    parsed_files_res
}

/// A portion is closed at the first file that brings it to this many snippets.
pub(crate) const SEMANTIC_PORTION_CHUNKS: usize = 512;

/// Embedded portions are saved together when this much time has passed since the
/// last save, or at this many snippets. So a kill loses one portion of a slow
/// model (about 70 s at 7 snippets a second), and a fast one does not wait for
/// many small transactions.
const SAVE_AFTER: std::time::Duration = std::time::Duration::from_secs(10);
const SAVE_AT_CHUNKS: usize = 4096;

/// A parsed file that is ready to be embedded.
pub(crate) struct SemanticFile {
    pub(crate) key: String,
    pub(crate) hash: String,
    pub(crate) chunks: Vec<AstChunk>,
}

/// Whole files that are embedded and then saved in one transaction.
#[derive(Default)]
pub(crate) struct SemanticPortion {
    /// `(path key, content hash)`
    pub(crate) files: Vec<(String, String)>,
    pub(crate) chunks: Vec<AstChunk>,
}

/// Cut `files` into portions of at least `target` snippets. A file is never
/// split, so a larger file makes a larger portion.
pub(crate) fn semantic_portions(files: Vec<SemanticFile>, target: usize) -> Vec<SemanticPortion> {
    let mut portions = Vec::new();
    let mut portion = SemanticPortion::default();
    for file in files {
        portion.files.push((file.key, file.hash));
        portion.chunks.extend(file.chunks);
        if portion.chunks.len() >= target {
            portions.push(std::mem::take(&mut portion));
        }
    }
    if !portion.files.is_empty() {
        portions.push(portion);
    }
    portions
}

/// Embed all portions with `workers` requests at a time. `take` gets each complete
/// portion with its vectors on the calling thread as soon as its last request is
/// answered, so in no fixed order; other requests go on meanwhile. Returns the
/// first failure: one of `embed` ends the requests, one of `take` also the taking.
pub(crate) fn embed_portions(
    portions: &[SemanticPortion],
    workers: usize,
    embed: impl Fn(&[AstChunk]) -> Result<Vec<Vec<f32>>, String> + Sync,
    mut take: impl FnMut(&SemanticPortion, Vec<Vec<f32>>) -> Result<(), String>,
) -> Option<String> {
    let jobs: Vec<(usize, usize, &[AstChunk])> = portions
        .iter()
        .enumerate()
        .flat_map(|(portion, content)| {
            let batches = content.chunks.chunks(SEMANTIC_EMBEDDING_BATCH_SIZE);
            batches
                .enumerate()
                .map(move |(batch, chunks)| (portion, batch, chunks))
        })
        .collect();
    let mut vectors: Vec<Vec<Option<Vec<Vec<f32>>>>> = portions
        .iter()
        .map(|p| vec![None; p.chunks.len().div_ceil(SEMANTIC_EMBEDDING_BATCH_SIZE)])
        .collect();
    // Takes the portion if none of its requests is missing.
    let mut take_complete = |portion: usize, batches: &mut Vec<Option<Vec<Vec<f32>>>>| {
        if batches.iter().any(Option::is_none) {
            return Ok(());
        }
        let complete = std::mem::take(batches).into_iter().flatten().flatten();
        take(&portions[portion], complete.collect())
    };

    let next_job = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Bounded, so that a slow save holds the requests back.
        let (sender, receiver) = std::sync::mpsc::sync_channel(64);
        for _ in 0..workers.max(1).min(jobs.len()) {
            let sender = sender.clone();
            let (jobs, embed, next_job, stopped) = (&jobs, &embed, &next_job, &stopped);
            scope.spawn(move || {
                while !stopped.load(Ordering::Relaxed) {
                    let job = next_job.fetch_add(1, Ordering::Relaxed);
                    let Some(&(portion, batch, chunks)) = jobs.get(job) else {
                        break;
                    };
                    let result = embed(chunks);
                    if result.is_err() {
                        stopped.store(true, Ordering::Relaxed);
                    }
                    if sender.send((portion, batch, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);

        let mut failure = None;
        // Files without snippets are complete from the start.
        for (portion, batches) in vectors.iter_mut().enumerate() {
            if batches.is_empty()
                && let Err(e) = take_complete(portion, batches)
            {
                stopped.store(true, Ordering::Relaxed);
                return Some(e);
            }
        }
        for (portion, batch, result) in receiver {
            let taken = match result {
                Ok(embedded) => {
                    vectors[portion][batch] = Some(embedded);
                    take_complete(portion, &mut vectors[portion])
                }
                Err(e) => {
                    failure.get_or_insert(e);
                    Ok(())
                }
            };
            if let Err(e) = taken {
                stopped.store(true, Ordering::Relaxed);
                failure.get_or_insert(e);
                break;
            }
        }
        failure
    })
}

/// Embed portion by portion and save what is ready from time to time. Returns
/// whether the vector index was built again. On an error the saved files stay,
/// and the message says how many.
pub(crate) fn embed_and_save_portions(
    semantic: &SemanticDiscovery,
    workers: usize,
    portions: &[SemanticPortion],
    json: bool,
) -> miette::Result<bool> {
    let total_files: usize = portions.iter().map(|p| p.files.len()).sum();
    let chunks_to_embed: usize = portions.iter().map(|p| p.chunks.len()).sum();
    if chunks_to_embed > 0 {
        emit_semantic_progress(
            json,
            &format!("Semantic index: embedding 0/{chunks_to_embed} chunks…"),
        );
    }

    let hide_bars = hide_semantic_progress_bars(json, crate::util::term::is_interactive());
    let pb_embed = ProgressBar::new(chunks_to_embed as u64);
    if hide_bars || chunks_to_embed == 0 {
        pb_embed.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    }
    pb_embed.set_style(
        semantic_bar_style(
            "  {spinner:.cyan} Embedding [{bar:40.green/dim}] {pos}/{len} chunks  {elapsed_precise}",
        )
        .progress_chars("█▓░"),
    );
    if !hide_bars && chunks_to_embed > 0 {
        pb_embed.enable_steady_tick(std::time::Duration::from_millis(80));
    }
    let embed_progress = NonTtyPhaseProgress::start("embedding", chunks_to_embed, "chunks", json);

    // A large run builds the index once at the end. It is dropped only when
    // there is something to write, and every later open builds a missing one.
    let mut rebuild = semantic.rebuilds_index_for(chunks_to_embed);
    let mut dropped = false;
    let mut saved_files = 0;
    let mut save = |ready: SemanticPortion, embeddings: Vec<Vec<f32>>| -> Result<(), String> {
        if rebuild && !dropped {
            semantic.drop_vector_index();
            dropped = true;
        }
        let healed = semantic
            .replace_files(&ready.files, ready.chunks, embeddings)
            .map_err(|e| {
                let message = format!("Saving the embeddings failed: {e}");
                // Also when a failure of the model server came first.
                warn!("{message}");
                message
            })?;
        if healed {
            rebuild = semantic.rebuilds_index_for(usize::MAX);
            dropped = rebuild;
        }
        saved_files += ready.files.len();
        Ok(())
    };
    let mut ready = SemanticPortion::default();
    let mut ready_embeddings = Vec::new();
    let mut last_save = std::time::Instant::now();
    // The workers must not capture `semantic`: it holds the store.
    let embedder = &semantic.embedder;
    let mut failure = embed_portions(
        portions,
        workers,
        |chunks| {
            let texts: Vec<String> = chunks.iter().map(|c| c.to_embedding_text()).collect();
            let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
            let embedded = embedder
                .embed_batch(&texts)
                .map_err(|e| format!("Embedding generation failed: {e}"));
            pb_embed.inc(chunks.len() as u64);
            embed_progress
                .counter
                .fetch_add(chunks.len(), Ordering::Relaxed);
            embedded
        },
        |portion, embeddings| {
            ready.files.extend_from_slice(&portion.files);
            ready.chunks.extend_from_slice(&portion.chunks);
            ready_embeddings.extend(embeddings);
            if ready.chunks.len() >= SAVE_AT_CHUNKS || last_save.elapsed() >= SAVE_AFTER {
                save(
                    std::mem::take(&mut ready),
                    std::mem::take(&mut ready_embeddings),
                )?;
                last_save = std::time::Instant::now();
            }
            Ok(())
        },
    );
    // The rest, also after a failure of the model server.
    if !ready.files.is_empty()
        && let Err(e) = save(ready, ready_embeddings)
    {
        failure.get_or_insert(e);
    }
    embed_progress.finish();
    pb_embed.finish_and_clear();

    if let Some(failure) = failure {
        // Soft C: never emit "embedding done" on failure.
        if dropped && let Err(e) = semantic.build_vector_index() {
            warn!("Failed to build the vector index again; the next run does it: {e}");
        }
        return Err(miette::miette!(
            "{failure}\n{saved_files} of the {total_files} files of this run are saved. Run the same command again to continue."
        ));
    }

    if chunks_to_embed == 0 {
        return Ok(false);
    }
    if let Some(line) = embedding_done_progress_line(chunks_to_embed, true) {
        emit_semantic_progress(json, &line);
    }
    if rebuild {
        let total = semantic.get_vector_count().unwrap_or(0);
        emit_semantic_progress(
            json,
            &format!(
                "Semantic index: rebuilding HNSW (~{total} total snippets; batch {chunks_to_embed} new)…"
            ),
        );
        let spinner = ProgressBar::new_spinner();
        if hide_bars {
            spinner.set_draw_target(indicatif::ProgressDrawTarget::hidden());
        }
        spinner.set_style(
            indicatif::ProgressStyle::with_template(
                "  {spinner:.yellow} Building HNSW index… {elapsed_precise}",
            )
            .unwrap_or_else(|_| indicatif::ProgressStyle::default_spinner()),
        );
        if !hide_bars {
            spinner.enable_steady_tick(std::time::Duration::from_millis(100));
        }
        info!("Building the vector index over {total} snippets...");
        semantic.build_vector_index()?;
        spinner.finish_and_clear();
    }
    emit_semantic_progress(
        json,
        &format!("Semantic index: ingest done ({chunks_to_embed} snippets)…"),
    );
    Ok(rebuild)
}
