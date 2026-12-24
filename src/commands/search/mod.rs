//! Codebase search command (`ledgerful search`).
//!
//! Machine output (0136):
//! - `--json` → single agent envelope (`schemaVersion: 1`)
//! - `--json-lines` → legacy NDJSON BridgeRecord stream

mod envelope;
mod preview;
mod retrieve;
mod trigrams;

pub use envelope::{
    HitEmit, SearchCollector, SearchEnvelope, SearchHit, SearchIndexStatus, SearchJsonMode,
    SearchSemantic,
};
pub(crate) use preview::{ASK_PREVIEW_CHARS, preview_semantic_hit};
pub(crate) use retrieve::{collect_token_lexical_hits, tokenize_search_query};
pub use retrieve::{is_identifier_likely, is_regex_likely};
pub use trigrams::execute_search_trigrams;

use retrieve::{perform_search, print_search_truncation_affordance};

use crate::commands::helpers::get_layout;
use crate::config::load::load_config;
use crate::index::staleness::AutoIndexAction;
use crate::index::warn_if_stale;
use crate::observability::stage::stage_span;
use crate::search::{TantivySearchEngine, needs_format_rebuild, rebuild_tantivy_index};
use crate::state::storage::StorageManager;
use miette::Result;
use owo_colors::{OwoColorize, Stream, Style};
use tracing::debug;

#[derive(Debug, Clone)]
pub struct SearchArgs {
    pub query: String,
    pub regex: bool,
    pub semantic: bool,
    pub limit: usize,
    pub index: bool,
    pub json_mode: SearchJsonMode,
    pub auto_index: bool,
    pub project_id: String,
    pub hybrid: bool,
}

impl SearchArgs {
    #[inline]
    pub fn is_machine(&self) -> bool {
        self.json_mode.is_machine()
    }
}

pub(crate) fn semantic_constructor_err_human_line(err: &miette::Report) -> String {
    format!("Semantic engine initialization failed: {err:#}")
}

pub(crate) fn apply_semantic_constructor_err(
    collector: &mut SearchCollector,
    args: &SearchArgs,
    err: &miette::Report,
) {
    if args.is_machine() {
        collector.set_semantic_error(format!("{err:#}"));
        return;
    }
    println!(
        "{} {}",
        "WARN".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold())),
        semantic_constructor_err_human_line(err)
    );
}

pub fn execute_search(args: SearchArgs) -> Result<()> {
    let layout = get_layout()?;
    let mut collector = SearchCollector::new(
        args.json_mode,
        args.project_id.clone(),
        args.query.clone(),
        args.limit,
    );

    // Track auto-index action so FTS rebuilds only when SQLite work ran (0128).
    let mut auto_index_action = AutoIndexAction::None;

    // --- Staleness check (applies to both semantic and BM25 paths) ---
    if !args.index {
        let config = {
            let _stage = stage_span!("config_load").entered();
            load_config(&layout)?
        };
        let threshold = config.index.stale_threshold_days;
        let storage_opt = {
            let _stage = stage_span!("storage_open").entered();
            StorageManager::open_read_only(&layout).ok()
        };

        if args.auto_index {
            // Missing DB must still bootstrap under --auto-index (same as ask).
            let storage = match storage_opt {
                Some(s) => s,
                None => {
                    layout.ensure_state_dir()?;
                    StorageManager::init_with_layout(&layout)?
                }
            };
            let auto_index_result = {
                let _stage = stage_span!("auto_index").entered();
                crate::index::staleness::try_auto_index(storage, threshold, &layout)
            };
            match auto_index_result {
                Ok((_storage, action)) => {
                    auto_index_action = action;
                }
                Err(e) => {
                    // B4 / 0136 B3: greppable remediation on stderr for human;
                    // machine modes emit **no** stdout then Err.
                    emit_auto_index_failed(&args, &e);
                    return Err(e);
                }
            }
        } else if let Some(storage) = storage_opt {
            let is_stale = warn_if_stale(&storage, threshold);
            if is_stale && !args.is_machine() && crate::util::term::is_interactive() {
                use inquire::Confirm;
                if let Ok(true) =
                    Confirm::new("Index is stale. Would you like to run auto-index now?")
                        .with_default(true)
                        .prompt()
                {
                    println!("Running auto-indexing...");
                    let auto_index_result = {
                        let _stage = stage_span!("auto_index").entered();
                        crate::index::staleness::try_auto_index(storage, threshold, &layout)
                    };
                    match auto_index_result {
                        Ok((_storage, action)) => {
                            auto_index_action = action;
                        }
                        Err(e) => {
                            emit_auto_index_failed(&args, &e);
                            return Err(e);
                        }
                    }
                }
            }
        }
    }

    // 0128 R1: rebuild FTS *before* any semantic early-return. Semantic hits
    // must not leave BM25 content-stale after SQLite Full/Incremental work.
    let auto_index_ran_work = matches!(
        auto_index_action,
        AutoIndexAction::FullBootstrap | AutoIndexAction::Incremental { .. }
    );
    let mut fts_rebuilt_for_auto_index = false;
    if auto_index_ran_work {
        if !args.is_machine() {
            println!(
                "{} Indexing repository for search...",
                "INIT".if_supports_color(Stream::Stdout, |s| s.style(Style::new().cyan().bold()))
            );
        }
        debug!("Post-auto-index full FTS rebuild (before semantic/BM25 query path)");
        let rebuild_result = {
            let _stage = stage_span!("fts_rebuild").entered();
            rebuild_tantivy_index(&layout)
        };
        match rebuild_result {
            Ok(()) => {
                fts_rebuilt_for_auto_index = true;
                if !args.is_machine() {
                    println!(
                        "{} Index built successfully.\n",
                        "DONE".if_supports_color(Stream::Stdout, |s| s
                            .style(Style::new().green().bold()))
                    );
                }
            }
            Err(e) => {
                // B4: greppable residual; continue so semantic/BM25 can still run.
                emit_fts_rebuild_failed(&args, &mut collector, /*document_count=*/ None, &e);
            }
        }
    }

    if args.semantic {
        collector.set_engine_mode("semantic");
        let config = {
            let _stage = stage_span!("config_load").entered();
            load_config(&layout)?
        };
        let storage = {
            let _stage = stage_span!("storage_open").entered();
            StorageManager::open_read_only(&layout)?
        };
        let cozo = storage
            .cozo()
            .ok_or_else(|| miette::miette!("CozoDB storage not initialized"))?;

        let emit_readiness =
            |collector: &mut SearchCollector,
             args: &SearchArgs,
             readiness: &crate::semantic::SemanticReadiness| {
                if args.is_machine() {
                    collector.set_semantic_readiness(readiness);
                } else {
                    for msg in crate::semantic::semantic_readiness_messages(readiness) {
                        let is_error =
                            msg.contains("dimension mismatch") || msg.contains("Dimension");
                        if is_error {
                            println!(
                                "{} {}",
                                "ERROR".if_supports_color(Stream::Stdout, |s| s
                                    .style(Style::new().red().bold())),
                                msg
                            );
                        } else {
                            println!(
                                "{} {}",
                                "WARN".if_supports_color(Stream::Stdout, |s| s
                                    .style(Style::new().yellow().bold())),
                                msg
                            );
                        }
                    }
                }
            };

        let (question, semantic_ready) = {
            let _stage = stage_span!("semantic_ready").entered();
            // 0746: the one request of a search; readiness and width follow from it.
            let question = crate::semantic::EmbeddedQuestion::ask(&config.local_model, &args.query);
            let ready = crate::semantic::SemanticDiscovery::for_question(
                config.local_model.clone(),
                cozo,
                question.clone(),
            )
            .and_then(|engine| {
                engine.check_readiness().map(|mut readiness| {
                    crate::semantic::overlay_semantic_walk_stale(
                        &mut readiness,
                        layout.root.as_std_path(),
                        cozo,
                    );
                    (engine, readiness)
                })
            });
            (question, ready)
        };
        let mut foreign_hits = 0;
        let (mut results, query_succeeded, semantic_readiness) = match semantic_ready {
            Ok((semantic_engine, readiness)) => {
                emit_readiness(&mut collector, &args, &readiness);
                debug!("Performing semantic search for: {}", args.query);
                if !args.is_machine() {
                    println!("[Search Mode: Semantic]");
                }
                let semantic_fetch = args.limit.saturating_add(1);
                let query_result = {
                    let _stage = stage_span!("semantic_query").entered();
                    semantic_engine.query_question(layout.root.as_std_path(), semantic_fetch)
                };
                match query_result {
                    Ok((r, filtered_foreign)) => {
                        if filtered_foreign > 0 {
                            foreign_hits = filtered_foreign;
                            collector.set_filtered_foreign_count(filtered_foreign);
                            debug!(
                                "Semantic query filtered {filtered_foreign} foreign path hit(s) outside work root"
                            );
                        }
                        (r, true, Some(readiness.clone()))
                    }
                    Err(e) => {
                        let failure_msg =
                            crate::semantic::semantic_query_failure_message(&readiness, &e);
                        if args.is_machine() {
                            collector.set_semantic_error(failure_msg);
                        } else {
                            println!(
                                "{} {}",
                                "WARN".if_supports_color(Stream::Stdout, |s| s
                                    .style(Style::new().yellow().bold())),
                                failure_msg
                            );
                        }
                        debug!("Semantic query failed: {e}");
                        (Vec::new(), false, Some(readiness))
                    }
                }
            }
            Err(e) => {
                let backend_status = question.backend_status(&config.local_model);
                if backend_status == crate::semantic::BackendStatus::Ready {
                    apply_semantic_constructor_err(&mut collector, &args, &e);
                    debug!("Semantic engine unavailable ({e}); falling through to BM25");
                    (Vec::new(), false, None)
                } else {
                    let readiness = crate::semantic::SemanticReadiness {
                        backend_status,
                        model_name: config.local_model.embedding_model.clone(),
                        dimensions: 0,
                        vector_count: 0,
                        zero_vector_count: 0,
                        is_stale: false,
                        dimension_mismatch: false,
                    };
                    emit_readiness(&mut collector, &args, &readiness);
                    if args.is_machine() {
                        collector.set_semantic_error(format!("{e:#}"));
                    }
                    debug!("Semantic engine unavailable ({e}); falling through to BM25");
                    (Vec::new(), false, Some(readiness))
                }
            }
        };

        if !results.is_empty() {
            let extra_lexical = collect_token_lexical_hits(
                &layout,
                &args.query,
                retrieve::displayed_semantic_for_reserved(&results, args.limit),
                args.limit,
            );
            // Keep semantic primary but reserve at least one slot so a
            // token-FTS path (e.g. config_verify.rs) can enter a full top-k.
            let reserved = extra_lexical.len().min(1).min(args.limit.saturating_sub(1));
            let truncated = results.len() > args.limit;
            results.truncate(args.limit.saturating_sub(reserved));
            let extra_lexical: Vec<_> = extra_lexical.into_iter().take(reserved).collect();
            collector.set_truncated(truncated);
            let work_root = layout.root.as_std_path();
            if args.is_machine() {
                for (path, name, offset, dist) in results {
                    let preview = preview::preview_semantic_hit(
                        work_root,
                        &path,
                        &name,
                        offset,
                        preview::SEARCH_PREVIEW_CHARS,
                    );
                    let score = 1.0 - dist as f64;
                    let content = preview.content;
                    let path = preview.path;
                    let bridge_content = match preview.line {
                        Some(line) => format!("{}:{}: {}", path, line, content),
                        None => format!("{}: {}", path, content),
                    };
                    let memory_id = format!("{}::{}", path, preview.name);
                    collector.push_hit(HitEmit {
                        kind: "insight",
                        path,
                        line: preview.line,
                        score: Some(score),
                        content,
                        bridge_content,
                        bridge_relevance: score,
                        bridge_memory_id: memory_id,
                        engine: Some("semantic"),
                        preview_unavailable_reason: preview.unavailable_reason,
                    });
                }
                for (path, score, snippet, line) in extra_lexical {
                    let path = crate::search::tantivy_engine::normalize_search_path(&path);
                    let bridge_content = match line {
                        Some(n) => format!("{path}:{n}: {snippet}"),
                        None => format!("{path}: {snippet}"),
                    };
                    collector.push_hit(HitEmit {
                        kind: "bm25_match",
                        path: path.clone(),
                        line,
                        score: Some(score as f64),
                        content: snippet,
                        bridge_content,
                        bridge_relevance: score as f64,
                        bridge_memory_id: path,
                        engine: Some("bm25"),
                        preview_unavailable_reason: None,
                    });
                }
            } else {
                println!(
                    "\n{}",
                    "Semantic Search Results:"
                        .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().cyan()))
                );
                for (path, name, offset, dist) in results {
                    let preview = preview::preview_semantic_hit(
                        work_root,
                        &path,
                        &name,
                        offset,
                        preview::SEARCH_PREVIEW_CHARS,
                    );
                    let header = preview::format_semantic_human(
                        &preview.name,
                        &preview.path,
                        preview.line,
                        dist,
                    );
                    println!("{header}");
                    if let Some(reason) = preview.unavailable_reason {
                        println!("{}", preview::format_semantic_unavailable_human(reason));
                    } else if !preview.content.is_empty() {
                        println!("  {}", preview.content.replace('\n', "\n  "));
                    }
                }
                for (path, score, snippet, line) in extra_lexical {
                    let path = crate::search::tantivy_engine::normalize_search_path(&path);
                    let line_bit = line.map(|n| format!(":{n}")).unwrap_or_default();
                    println!("- {path}{line_bit} [bm25: {score:.4}]");
                    if !snippet.is_empty() {
                        println!("  {}", snippet.replace('\n', "\n  "));
                    }
                }
                if truncated {
                    print_search_truncation_affordance();
                }
                println!();
            }
            collector.finish();
            return Ok(());
        }

        // Only after a successful query that returned no hits (true empty / no-matches).
        if query_succeeded
            && !args.is_machine()
            && let Some(ref readiness) = semantic_readiness
        {
            println!(
                "{} ⚠️ {}",
                "WARN".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold())),
                if foreign_hits > 0 {
                    crate::semantic::semantic_foreign_index_message().to_string()
                } else {
                    crate::semantic::semantic_empty_result_message(readiness)
                }
            );
        }
    }

    let mut use_regex = args.regex;
    let mut use_hybrid = args.hybrid;
    if !args.semantic && !args.regex && !use_hybrid {
        if is_regex_likely(&args.query) {
            use_regex = true;
        } else if is_identifier_likely(&args.query) {
            use_hybrid = true;
        }
    }

    let engine_mode = if use_hybrid {
        "hybrid"
    } else if use_regex {
        "regex"
    } else {
        "bm25"
    };
    // Semantic fallthrough keeps semantic meta but engine_mode reflects BM25 path
    // actually used for hits (requested mode already stored if pure semantic returned).
    if !args.semantic {
        collector.set_engine_mode(engine_mode);
    } else {
        // Fallthrough after semantic empty/error: hits are non-semantic; mode still
        // names the BM25/hybrid/regex path that produces results[].kind.
        collector.set_engine_mode(engine_mode);
    }

    let index_path = layout.search_index_dir();
    // 0626: this engine may stay open while `rebuild_tantivy_index` commits
    // below, so it must not run a `meta.json` watcher (on Windows its open handle
    // failed the commit's replace with os error 5). Its reader is a snapshot taken
    // here; every path that serves it after a rebuild attempt refreshes first.
    let engine = {
        let _stage = stage_span!("index_open").entered();
        TantivySearchEngine::open_or_create_for_write(index_path.as_std_path())?
    };

    // 0126: capture pre_count BEFORE rebuild — StreamIndexer consumes engine.
    let pre_count = engine.document_count();

    // 0141: format stamp (tokenizer dual-emit) forces rebuild even when schema
    // is unchanged and docs are present. Stamp check before empty-only path.
    let stamp_rebuild = needs_format_rebuild(index_path.as_std_path());

    // 0128: full FTS rebuild when auto-index ran SQLite Full/Incremental work
    // (already done above if successful), or explicit --index / empty docs /
    // format stamp mismatch. Single rebuild path (no double rebuild).
    // Never rebuild on every search when AutoIndexAction::None, docs present,
    // and stamp matches.
    let needs_fts_rebuild = args.index
        || pre_count == 0
        || (auto_index_ran_work && !fts_rebuilt_for_auto_index)
        || stamp_rebuild;

    let engine = if needs_fts_rebuild {
        if !args.is_machine() && !fts_rebuilt_for_auto_index {
            println!(
                "{} Indexing repository for search...",
                "INIT".if_supports_color(Stream::Stdout, |s| s.style(Style::new().cyan().bold()))
            );
        }
        debug!("Indexing repository for search...");
        let rebuild_result = {
            let _stage = stage_span!("fts_rebuild").entered();
            rebuild_tantivy_index(&layout)
        };
        match rebuild_result {
            Ok(()) => {
                // write_stamp runs inside rebuild_tantivy_index on success.
                if !args.is_machine() {
                    println!(
                        "{} Index built successfully.\n",
                        "DONE".if_supports_color(Stream::Stdout, |s| s
                            .style(Style::new().green().bold()))
                    );
                }
                {
                    let _stage = stage_span!("index_open").entered();
                    let engine = TantivySearchEngine::open_or_create(index_path.as_std_path())?;
                    engine.verify_index_integrity(index_path.as_std_path())?;
                    debug!("Tantivy index integrity verified.");
                    engine
                }
            }
            // Soft concurrency (0141): stamp-driven rebuild may fail under worktree
            // writer contention. Never trust the pre-rebuild reader after failure —
            // rebuild clears the index first, so re-open from disk and only soft-
            // continue when documents remain. Empty/corrupt post-failure → hard err.
            Err(e) if stamp_rebuild && !args.index && pre_count > 0 => {
                let stamp_reopen = {
                    let _stage = stage_span!("index_open").entered();
                    TantivySearchEngine::open_or_create(index_path.as_std_path())
                };
                match stamp_reopen {
                    Ok(reopened) if reopened.document_count() > 0 => {
                        if !args.is_machine() {
                            eprintln!(
                                "{} Search format-stamp rebuild failed (using on-disk index with {} docs): {e}",
                                "WARN".if_supports_color(Stream::Stderr, |s| s
                                    .style(Style::new().yellow().bold())),
                                reopened.document_count()
                            );
                        }
                        reopened
                    }
                    Ok(_) => {
                        // Cleared or empty after failed rebuild — do not pretend success.
                        return Err(e);
                    }
                    Err(_reopen_err) => return Err(e),
                }
            }
            Err(e) if auto_index_ran_work && !args.index => {
                // B4 residual (retry after early rebuild failed, or empty-doc path).
                let (engine, served) = serve_after_failed_rebuild(
                    &args,
                    collector,
                    engine,
                    index_path.as_std_path(),
                    pre_count,
                    e,
                    SearchCollector::finish,
                )?;
                collector = served;
                engine
            }
            Err(e) => return Err(e),
        }
    } else if fts_rebuilt_for_auto_index {
        // Early rebuild already ran — re-open so BM25 sees fresh docs.
        {
            let _stage = stage_span!("index_open").entered();
            let engine = TantivySearchEngine::open_or_create(index_path.as_std_path())?;
            engine.verify_index_integrity(index_path.as_std_path())?;
            engine
        }
    } else {
        engine
    };

    let post_count = engine.document_count();

    // Empty-index honesty: do not collapse into silent no-matches for agents.
    // Envelope has a single searchIndexStatus slot — do not overwrite a more
    // specific fts_rebuild_failed signal (0136 codex P2). Lines mode still
    // emits both BridgeRecords (legacy multi-line honesty).
    if pre_count == 0 {
        let skip_empty_status = args.json_mode.is_envelope() && collector.has_search_index_status();
        if !skip_empty_status {
            emit_search_index_status(&args, &mut collector, post_count);
        }
        // Still empty after rebuild: status alone is enough (skip zero-hit noise).
        if post_count == 0 {
            collector.finish();
            return Ok(());
        }
    }

    {
        let _stage = stage_span!("lexical_query").entered();
        perform_search(
            engine,
            &layout.root,
            &args,
            &mut collector,
            use_regex,
            use_hybrid,
        )?;
    }

    collector.finish();
    Ok(())
}

/// After a failed rebuild, bring the pre-rebuild engine to the committed state on
/// disk: reload its manual reader, or reopen if the reload fails. An error means
/// no trustworthy reader exists (the caller then returns the rebuild error).
/// B4 residual after a failed FTS rebuild (0626): record `fts_rebuild_failed`,
/// then serve the index as committed on disk, never the pre-rebuild snapshot.
/// When the index cannot be reloaded or reopened either, there is nothing to
/// query: `finish` still emits the envelope, so `--json` callers keep the
/// status and remediation, and the rebuild error is returned.
fn serve_after_failed_rebuild(
    args: &SearchArgs,
    mut collector: SearchCollector,
    engine: TantivySearchEngine,
    index_path: &std::path::Path,
    pre_count: usize,
    error: miette::Report,
    finish: impl FnOnce(SearchCollector),
) -> Result<(TantivySearchEngine, SearchCollector)> {
    emit_fts_rebuild_failed(args, &mut collector, Some(pre_count), &error);
    match refresh_after_failed_rebuild(engine, index_path) {
        Ok(engine) => Ok((engine, collector)),
        Err(_refresh_err) => {
            finish(collector);
            Err(error)
        }
    }
}

fn refresh_after_failed_rebuild(
    engine: TantivySearchEngine,
    index_path: &std::path::Path,
) -> Result<TantivySearchEngine> {
    if engine.reload_reader().is_ok() {
        return Ok(engine);
    }
    drop(engine);
    let _stage = stage_span!("index_open").entered();
    TantivySearchEngine::open_or_create_for_write(index_path)
}

/// B4 honesty when post-auto-index full FTS rebuild fails.
fn emit_fts_rebuild_failed(
    args: &SearchArgs,
    collector: &mut SearchCollector,
    document_count: Option<usize>,
    err: &miette::Report,
) {
    if args.is_machine() {
        collector.set_search_index_status(SearchIndexStatus {
            state: "fts_rebuild_failed".to_string(),
            document_count,
            remediation: Some("ledgerful index --incremental".to_string()),
            error: None,
        });
    } else {
        eprintln!(
            "{} Search full-text rebuild failed after auto-index: {err}. Run {} to refresh BM25.",
            "WARN".if_supports_color(Stream::Stderr, |s| s.style(Style::new().yellow().bold())),
            "ledgerful index --incremental"
                .if_supports_color(Stream::Stderr, |s| s.style(Style::new().cyan().bold()))
        );
    }
}

/// B4 / 0136 B3: SQLite auto-index (`try_auto_index`) fails before FTS.
/// Under **both** machine modes: **no** machine stdout (then caller returns Err).
fn emit_auto_index_failed(args: &SearchArgs, err: &miette::Report) {
    if args.is_machine() {
        // Fatal class: no BridgeRecord line, no partial envelope.
        return;
    }
    eprintln!(
        "{} Search auto-index failed: {err}. Run {} to refresh the index.",
        "WARN".if_supports_color(Stream::Stderr, |s| s.style(Style::new().yellow().bold())),
        "ledgerful index --incremental"
            .if_supports_color(Stream::Stderr, |s| s.style(Style::new().cyan().bold()))
    );
}

/// Emit human WARN / machine `searchIndexStatus` when the index was empty before
/// query (0126).
fn emit_search_index_status(args: &SearchArgs, collector: &mut SearchCollector, post_count: usize) {
    let state = if post_count == 0 {
        "empty_after_rebuild"
    } else {
        "was_empty"
    };

    if args.is_machine() {
        let remediation = if post_count == 0 {
            Some(
                "Rebuild already ran; no indexable content found (empty repo, \
                 ignore patterns, or filters). Check ignore patterns. \
                 `ledgerful index` may re-try but will not invent files."
                    .to_string(),
            )
        } else {
            None
        };
        collector.set_search_index_status(SearchIndexStatus {
            state: state.to_string(),
            document_count: Some(post_count),
            remediation,
            error: None,
        });
    } else if post_count == 0 {
        println!(
            "{} Search index empty after rebuild (0 documents). No indexable \
             content found — check ignore patterns; empty repo or filters may \
             leave the index empty.",
            "WARN".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
    } else {
        println!(
            "{} Search index was empty; rebuilt to {post_count} document(s).",
            "WARN".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
    }
}

#[cfg(test)]
mod constructor_err_tests {
    use super::*;

    #[test]
    #[allow(non_snake_case)]
    fn search_constructor_err__human_prints_real_error_not_empty_index() {
        let err = miette::miette!(
            "Could not read stored snippet_embedding dimension; refusing to open the vector store (index not modified)."
        );
        let line = semantic_constructor_err_human_line(&err);
        assert!(
            line.contains("Semantic engine initialization failed"),
            "got: {line}"
        );
        assert!(
            !line.contains("Semantic index is empty"),
            "constructor Err must not look like empty-index: {line}"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn search_constructor_err__json_semantic_error_without_ready_empty() {
        let mut collector =
            SearchCollector::new(SearchJsonMode::Envelope, "proj".into(), "q".into(), 10);
        let args = SearchArgs {
            query: "q".into(),
            regex: false,
            semantic: true,
            limit: 10,
            index: false,
            json_mode: SearchJsonMode::Envelope,
            auto_index: false,
            project_id: "proj".into(),
            hybrid: false,
        };
        let err = miette::miette!("Could not read stored snippet_embedding dimension");
        apply_semantic_constructor_err(&mut collector, &args, &err);
        let sem = collector.semantic_for_test().expect("semantic.error set");
        assert!(
            sem.error
                .as_ref()
                .expect("error")
                .contains("snippet_embedding")
        );
        assert_eq!(sem.backend_status, "unknown");
        assert_ne!(
            sem.backend_status, "ready",
            "must not emit Ready+empty readiness on constructor Err"
        );
    }
}

#[cfg(test)]
mod failed_rebuild_reader_tests {
    use super::*;
    use tantivy::TantivyDocument;

    fn commit_docs(engine: &TantivySearchEngine, paths: &[&str]) {
        let path_field = engine.schema().get_field("path").expect("path field");
        let mut writer = engine.get_writer(15_000_000).expect("writer");
        for path in paths {
            let mut doc = TantivyDocument::default();
            doc.add_text(path_field, *path);
            writer.add_document(doc).expect("add");
        }
        writer.commit().expect("commit");
    }

    /// 0626 (review amendment 1): the search command's pre-rebuild engine reads a
    /// manual snapshot. When a rebuild fails after its `clear()` has committed,
    /// the failure arm must not serve the old documents.
    #[test]
    fn failed_rebuild_refresh_serves_the_committed_clear_not_the_snapshot() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let seed = TantivySearchEngine::open_or_create_for_write(dir.path()).expect("seed");
        commit_docs(&seed, &["src/a.rs", "src/b.rs"]);
        drop(seed);

        let pre_rebuild = TantivySearchEngine::open_or_create_for_write(dir.path()).expect("open");
        assert_eq!(pre_rebuild.document_count(), 2);
        // The rebuild's own engine commits the clear, then (in the real path) fails.
        let rebuild = TantivySearchEngine::open_or_create_for_write(dir.path()).expect("rebuild");
        rebuild.clear().expect("clear commits");
        drop(rebuild);
        assert_eq!(
            pre_rebuild.document_count(),
            2,
            "precondition: the pre-rebuild reader is a stale snapshot until refreshed"
        );

        let served = refresh_after_failed_rebuild(pre_rebuild, dir.path()).expect("refresh");
        assert_eq!(
            served.document_count(),
            0,
            "the failure arm must serve the committed (cleared) index"
        );
    }

    /// 0626 (completion review P2): when the failed rebuild leaves an index that
    /// can be neither reloaded nor reopened, `search --json` must still emit its
    /// envelope with `fts_rebuild_failed` and the remediation, return the rebuild
    /// error, and never query the pre-rebuild snapshot.
    #[test]
    fn unreadable_index_after_failed_rebuild_still_emits_the_status_envelope() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let seed = TantivySearchEngine::open_or_create_for_write(dir.path()).expect("seed");
        commit_docs(&seed, &["src/a.rs", "src/b.rs"]);
        drop(seed);
        let pre_rebuild = TantivySearchEngine::open_or_create_for_write(dir.path()).expect("open");
        // The failed rebuild left meta.json unreadable: reload and reopen both fail.
        std::fs::write(dir.path().join("meta.json"), b"{ not json").expect("corrupt meta.json");
        assert!(
            TantivySearchEngine::open_or_create_for_write(dir.path()).is_err(),
            "precondition: the index cannot be reopened"
        );

        let args = SearchArgs {
            query: "q".into(),
            regex: false,
            semantic: false,
            limit: 10,
            index: false,
            json_mode: SearchJsonMode::Envelope,
            auto_index: true,
            project_id: "proj".into(),
            hybrid: false,
        };
        let collector =
            SearchCollector::new(SearchJsonMode::Envelope, "proj".into(), "q".into(), 10);
        let finished = std::cell::RefCell::new(None);
        let outcome = serve_after_failed_rebuild(
            &args,
            collector,
            pre_rebuild,
            dir.path(),
            2,
            miette::miette!("rebuild failed: os error 5"),
            |collector: SearchCollector| {
                *finished.borrow_mut() = Some(collector.search_index_status_for_test().cloned());
            },
        );

        let error = match outcome {
            Ok(_) => panic!("an unreadable index must not be served"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("rebuild failed: os error 5"),
            "the rebuild error is returned unchanged: {error}"
        );
        let status = finished
            .into_inner()
            .expect("the envelope is finished before the error is returned");
        let status = status.expect("searchIndexStatus is set");
        assert_eq!(status.state, "fts_rebuild_failed");
        assert_eq!(status.document_count, Some(2));
        assert_eq!(
            status.remediation.as_deref(),
            Some("ledgerful index --incremental")
        );
    }
}

#[cfg(test)]
mod stage_inventory_tests {
    #[test]
    fn search_stage_span_literals_are_the_frozen_eight() {
        let src = include_str!("mod.rs");
        let mut names = std::collections::BTreeSet::new();
        let needle = "stage_span!(\"";
        let mut rest = src;
        while let Some(i) = rest.find(needle) {
            let after = &rest[i + needle.len()..];
            if let Some(end) = after.find('"') {
                names.insert(after[..end].to_string());
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
        let expected: std::collections::BTreeSet<String> = [
            "auto_index",
            "fts_rebuild",
            "lexical_query",
            "semantic_query",
            "config_load",
            "storage_open",
            "index_open",
            "semantic_ready",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(names, expected, "stage_span names: {names:?}");
    }
}
