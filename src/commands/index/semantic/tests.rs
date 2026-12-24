use super::progress::*;
use super::stages::*;
use super::*;
use crate::config::model::Config;
use crate::index::symbols::SymbolKind;
use crate::semantic::chunker::AstChunk;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use std::sync::atomic::{AtomicUsize, Ordering};

fn chunk(name: &str) -> AstChunk {
    AstChunk {
        file_path: "src/lib.rs".to_string(),
        name: name.to_string(),
        qualified_name: None,
        kind: SymbolKind::Function,
        content: format!("fn {name}() {{}}"),
        docstring: None,
        range: (0, 0),
        lines: (1, 1),
        offset: 0,
    }
}

fn portion_of(name: &str, chunks: usize) -> SemanticPortion {
    SemanticPortion {
        files: vec![(name.to_string(), "hash".to_string())],
        chunks: (0..chunks).map(|i| chunk(&format!("{name}{i}"))).collect(),
    }
}

/// A vector that names its snippet, so that a mix-up shows.
fn vector_for(chunk: &AstChunk) -> Vec<f32> {
    chunk.name.bytes().map(f32::from).collect()
}

#[test]
fn embed_portions_pairs_vectors_and_keeps_the_limit_of_requests() {
    let portions = [
        portion_of("a", 20),
        portion_of("empty", 0),
        portion_of("b", 3),
        portion_of("c", 40),
    ];
    let (active, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let others = AtomicUsize::new(0);
    let mut taken = Vec::new();

    let failure = embed_portions(
        &portions,
        3,
        |chunks| {
            assert!(chunks.len() <= SEMANTIC_EMBEDDING_BATCH_SIZE);
            most.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            // The first request ends after the three other portions are taken.
            let started = std::time::Instant::now();
            while chunks[0].name == "a0"
                && others.load(Ordering::SeqCst) < 3
                && started.elapsed().as_secs() < 20
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(chunks.iter().map(vector_for).collect())
        },
        |portion, vectors| {
            let expected: Vec<Vec<f32>> = portion.chunks.iter().map(vector_for).collect();
            assert_eq!(vectors, expected);
            taken.push(portion.files[0].0.clone());
            others.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );

    assert_eq!(failure, None);
    // `a` waited for its slow request and did not hold the others back.
    assert_eq!(taken.first().map(String::as_str), Some("empty"));
    assert_eq!(taken.last().map(String::as_str), Some("a"));
    assert_eq!(taken.len(), 4);
    assert!((2..=3).contains(&most.load(Ordering::SeqCst)));
}

#[test]
fn embed_portions_asks_for_more_while_a_portion_is_taken() {
    let portions = [portion_of("a", 8), portion_of("b", 8), portion_of("c", 8)];
    let requests = AtomicUsize::new(0);
    let failure = embed_portions(
        &portions,
        1,
        |chunks| {
            requests.fetch_add(1, Ordering::SeqCst);
            Ok(chunks.iter().map(vector_for).collect())
        },
        |_, _| {
            let started = std::time::Instant::now();
            while requests.load(Ordering::SeqCst) < 3 {
                if started.elapsed().as_secs() > 20 {
                    return Err("the requests wait for the save".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Ok(())
        },
    );
    assert_eq!(failure, None);
}

#[test]
fn embed_portions_stops_at_a_failure_and_keeps_what_is_complete() {
    let portions: Vec<_> = ["a", "b", "c", "d"].map(|n| portion_of(n, 16)).into();
    let requests = AtomicUsize::new(0);
    let embed = |chunks: &[AstChunk]| -> Result<Vec<Vec<f32>>, String> {
        requests.fetch_add(1, Ordering::SeqCst);
        if chunks[0].name == "c0" {
            return Err("server gone".to_string());
        }
        Ok(chunks.iter().map(vector_for).collect())
    };
    let mut taken = 0;
    let failure = embed_portions(&portions, 1, embed, |_, _| {
        taken += 1;
        Ok(())
    });
    assert_eq!(failure.as_deref(), Some("server gone"));
    assert_eq!((taken, requests.load(Ordering::SeqCst)), (2, 5));

    let mut offered = 0;
    let failure = embed_portions(&portions[..2], 2, embed, |_, _| {
        offered += 1;
        Err("disk full".to_string())
    });
    assert_eq!(failure.as_deref(), Some("disk full"));
    assert_eq!(offered, 1);
}

/// 0758: portions hold whole files, also a file larger than a portion.
#[test]
fn semantic_portions_never_split_a_file() {
    let file = |key: &str, count: usize| SemanticFile {
        key: key.to_string(),
        hash: format!("hash-{key}"),
        chunks: (0..count).map(|i| chunk(&format!("{key}_{i}"))).collect(),
    };
    let portions = semantic_portions(
        vec![
            file("a", 3),
            file("big", 9),
            file("none", 0),
            file("b", 4),
            file("c", 1),
        ],
        4,
    );
    let shape: Vec<(Vec<&str>, usize)> = portions
        .iter()
        .map(|p| {
            let keys = p.files.iter().map(|(key, _)| key.as_str()).collect();
            (keys, p.chunks.len())
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            (vec!["a", "big"], 12),
            (vec!["none", "b"], 4),
            (vec!["c"], 1),
        ]
    );
    assert!(semantic_portions(Vec::new(), 4).is_empty());
}

// ── 0167 non-TTY progress step (0161-A) ─────────────────────────────────
// Poller only starts when total > 1 (caller gate in NonTtyPhaseProgress::start).

#[test]
fn non_tty_progress_step_matrix() {
    assert_eq!(non_tty_progress_step(0), 1);
    assert_eq!(non_tty_progress_step(1), 1);
    assert_eq!(non_tty_progress_step(2), 1);
    assert_eq!(non_tty_progress_step(20), 1);
    assert_eq!(non_tty_progress_step(25), 1);
    assert_eq!(non_tty_progress_step(100), 5);
    assert_eq!(non_tty_progress_step(500), 25);
    // Large totals must not clamp to 25 (0161 flood: ~522 mid-lines).
    assert_eq!(non_tty_progress_step(13_065), 653);
    assert_ne!(non_tty_progress_step(13_065), 25);
}

/// Soft E (0167 D8): bars/spinners hidden under `--json` even when TTY is interactive.
#[test]
fn hide_semantic_progress_bars_matrix() {
    // json | interactive | hide
    assert!(hide_semantic_progress_bars(true, true));
    assert!(hide_semantic_progress_bars(true, false));
    assert!(!hide_semantic_progress_bars(false, true));
    assert!(hide_semantic_progress_bars(false, false));
}

/// Soft C (0167 D6): "embedding done" line only when embed collect succeeded.
#[test]
fn embedding_done_progress_line_only_on_success() {
    let ok = embedding_done_progress_line(42, true).expect("Ok path must emit a line");
    assert!(
        ok.contains("embedding done") && ok.contains("42"),
        "success line: {ok}"
    );
    assert!(
        embedding_done_progress_line(42, false).is_none(),
        "failure path must not produce an embedding-done line"
    );
    assert!(embedding_done_progress_line(0, false).is_none());
}

// ── 0161 mode resolution matrix ────────────────────────────────────────

#[test]
fn resolve_mode_cold_neither_is_full_cold_store() {
    let (incr, reason) = resolve_semantic_index_mode(false, false, 0);
    assert!(!incr);
    assert_eq!(reason, "cold-store");
}

#[test]
fn resolve_mode_warm_neither_is_auto_incremental() {
    let (incr, reason) = resolve_semantic_index_mode(false, false, 42);
    assert!(incr);
    assert_eq!(reason, "auto-incremental");
}

/// Pure cold-store alias of `resolve_mode_cold_neither_is_full_cold_store`.
///
/// Documents the wipe-edge product rule: warm SoT is `vector_count > 0` only.
/// Orphan file hashes with zero vectors still resolve to full / `cold-store`
/// (not a separate wipe-edge mode string).
#[test]
fn resolve_mode_wipe_edge_orphan_hashes_is_pure_cold_store_alias() {
    let (incr, reason) = resolve_semantic_index_mode(false, false, 0);
    assert!(!incr);
    assert_eq!(reason, "cold-store");
}

#[test]
fn resolve_mode_full_wins_over_incremental_and_warm() {
    let (incr, reason) = resolve_semantic_index_mode(true, true, 999);
    assert!(!incr);
    assert_eq!(reason, "--full");
}

#[test]
fn resolve_mode_explicit_incremental() {
    let (incr, reason) = resolve_semantic_index_mode(false, true, 0);
    assert!(incr);
    assert_eq!(reason, "explicit-incremental");
    let (incr_warm, reason_warm) = resolve_semantic_index_mode(false, true, 10);
    assert!(incr_warm);
    assert_eq!(reason_warm, "explicit-incremental");
}

#[test]
fn resolve_mode_vector_count_zero_never_panics() {
    // unwrap_or(0) path: callers pass 0 on error; pure fn must not panic.
    let _ = resolve_semantic_index_mode(false, false, 0);
    let _ = resolve_semantic_index_mode(false, false, usize::MAX);
}

/// 0161 Codex R1 / B7: production `get_vector_count().unwrap_or(0)` must resolve
/// cold-store (full) without panic — count Err and missing relation both map to 0.
#[test]
fn count_error_or_zero_treated_as_cold_store_no_panic() {
    // Production call site (execute_semantic_index):
    //   let vector_count = semantic.get_vector_count().unwrap_or(0);
    //   resolve_semantic_index_mode(..., vector_count)
    // Same soft-fail contract as production unwrap_or(0).
    fn soft_vector_count(count: Result<usize, miette::Report>) -> usize {
        count.unwrap_or(0)
    }
    let vector_count = soft_vector_count(Err(miette::miette!("cozo count failed")));
    assert_eq!(vector_count, 0);
    let (incremental, reason) = resolve_semantic_index_mode(false, false, vector_count);
    assert!(
        !incremental,
        "count error must not warm-skip into incremental"
    );
    assert_eq!(reason, "cold-store");
    // Ok(0) / missing-relation path also resolves cold.
    assert_eq!(soft_vector_count(Ok(0)), 0);
    let (incr0, reason0) = resolve_semantic_index_mode(false, false, soft_vector_count(Ok(0)));
    assert!(!incr0);
    assert_eq!(reason0, "cold-store");
    // Bounds: huge counts still pure / non-panicking.
    let _ = resolve_semantic_index_mode(false, false, usize::MAX);
}

/// 0161 Codex R1 / B7: orphan file hashes + zero vectors ⇒ full/`cold-store` on the
/// real post-purge execute path, and C1 filter re-processes (not silent up-to-date).
///
/// Mirrors `execute_semantic_index` order: purge → get_vector_count → resolve → filter.
#[test]
fn wipe_edge_orphan_hashes_execute_path_cold_store_and_reprocesses() {
    use crate::config::model::LocalModelConfig;
    use crate::semantic::SemanticDiscovery;
    use crate::state::storage_cozo::CozoStorage;

    let storage = CozoStorage::new_in_memory().expect("cozo");
    let config = LocalModelConfig {
        dimensions: 3,
        disable_hnsw: true,
        ..Default::default()
    };
    let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
    semantic.ensure_file_hash_schema().expect("hash schema");

    // Plant orphan hash rows with zero snippet_embedding vectors (dim-wipe edge).
    let path_key = "src/orphan.rs";
    let content_hash = "deadbeef_hash_only_no_vectors";
    semantic
        .record_file_hash(path_key, content_hash)
        .expect("record orphan hash");
    assert!(
        semantic
            .is_file_hash_current(path_key, content_hash)
            .expect("hash lookup"),
        "precondition: hash must be current"
    );
    assert!(
        !semantic.file_has_snippets(path_key),
        "precondition: no snippet rows for orphan hash"
    );

    // Execute-path order: dual foreign purge BEFORE warm detection.
    let work_root = tempfile::tempdir().expect("work root");
    let purged = semantic
        .purge_foreign_semantic_keys(work_root.path())
        .expect("purge");
    assert_eq!(
        purged, 0,
        "relative orphan hash is not foreign; purge must not remove it"
    );

    // Warm SoT = vector_count > 0 after purge (safe 0 on error — never panic).
    let vector_count = semantic.get_vector_count().unwrap_or(0);
    assert_eq!(
        vector_count, 0,
        "hash-only store must report zero vectors (not warm)"
    );

    let (incremental, reason) = resolve_semantic_index_mode(false, false, vector_count);
    assert!(
        !incremental,
        "orphan hashes + empty vectors must full-bootstrap, not auto-incremental"
    );
    assert_eq!(reason, "cold-store");

    // C1: hash-current without snippets still re-processes when the file
    // would produce chunks (unknown here — no path). Empty-chunk skip is
    // `skip_warm_incremental_file`.
    let would_skip = semantic
        .is_file_hash_current(path_key, content_hash)
        .expect("hash lookup")
        && semantic.file_has_snippets(path_key);
    assert!(
        !would_skip,
        "hash-current without snippets must re-process (not silent up-to-date)"
    );
}

#[test]
fn skip_warm_incremental_file_skips_hash_current_declaration_only_mod() {
    use crate::config::model::LocalModelConfig;
    use crate::semantic::SemanticDiscovery;
    use crate::semantic::chunker::semantic_file_content_hash;
    use crate::state::storage_cozo::CozoStorage;
    use std::path::Path;

    let storage = CozoStorage::new_in_memory().expect("cozo");
    let config = LocalModelConfig {
        dimensions: 3,
        disable_hnsw: true,
        ..Default::default()
    };
    let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
    semantic.ensure_file_hash_schema().expect("hash schema");

    let path = Path::new("mod.rs");
    let content = "mod provenance;\n";
    let hash = semantic_file_content_hash(content);
    semantic
        .record_file_hash("mod.rs", &hash)
        .expect("record hash");
    assert!(
        skip_warm_incremental_file(&semantic, path, content, "mod.rs", &hash),
        "declaration-only mod.rs must not block up_to_date"
    );
}

#[test]
fn skip_warm_incremental_file_reprocesses_stale_raw_hash() {
    use crate::config::model::LocalModelConfig;
    use crate::semantic::SemanticDiscovery;
    use crate::semantic::chunker::semantic_file_content_hash;
    use crate::state::storage_cozo::CozoStorage;
    use std::path::Path;

    let storage = CozoStorage::new_in_memory().expect("cozo");
    let config = LocalModelConfig {
        dimensions: 3,
        disable_hnsw: true,
        ..Default::default()
    };
    let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
    semantic.ensure_file_hash_schema().expect("hash schema");

    let path = Path::new("src/lib.rs");
    let content = "fn free_fn() {}\n";
    let raw = blake3::hash(content.as_bytes()).to_hex().to_string();
    semantic
        .record_file_hash("src/lib.rs", &raw)
        .expect("record raw hash");
    let grain = semantic_file_content_hash(content);
    assert_ne!(grain, raw);
    assert!(
        !skip_warm_incremental_file(&semantic, path, content, "src/lib.rs", &grain),
        "old raw blake3 must be treated as stale"
    );
}

#[test]
fn warm_skip_reprocesses_on_lookup_error() {
    use crate::config::model::LocalModelConfig;
    use crate::semantic::SemanticDiscovery;
    use crate::state::storage_cozo::CozoStorage;
    use std::path::Path;

    let storage = CozoStorage::new_in_memory().expect("cozo");
    let config = LocalModelConfig {
        dimensions: 3,
        disable_hnsw: true,
        ..Default::default()
    };
    let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
    semantic.ensure_file_hash_schema().expect("hash schema");
    storage
        .run_script("::remove semantic_file_hash")
        .expect("drop hash relation");

    // The legacy `bool` accessor already returned `false` here, so assert the
    // classification itself before the skip decision.
    assert!(
        semantic
            .is_file_hash_current("src/test.rs", "dummy")
            .is_err(),
        "missing relation must be a lookup error, not a mismatch"
    );

    let content = "fn test() {}\n";
    assert!(
        !skip_warm_incremental_file(
            &semantic,
            Path::new("src/test.rs"),
            content,
            "src/test.rs",
            "dummy"
        ),
        "a lookup error must reprocess, never abort candidate discovery"
    );
}

#[test]
fn semantic_dry_run_labels_orphans_and_does_not_mutate_store() {
    use crate::config::model::LocalModelConfig;
    use crate::semantic::SemanticDiscovery;
    use crate::semantic::vector_store::count_snippet_embedding_rows;
    use crate::state::layout::Layout;
    use crate::state::storage_cozo::CozoStorage;
    use camino::Utf8PathBuf;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8");
    std::fs::create_dir_all(tmp.path().join("src")).expect("mkdir");
    std::fs::write(tmp.path().join("src/lib.rs"), "fn current() {}\n").expect("write");
    let layout = Layout::new(&root);
    layout.ensure_state_dir().expect("state");
    let cozo_path = layout.state_subdir().join("ledger.cozo");
    {
        let storage = CozoStorage::new(cozo_path.as_std_path()).expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            embedding_model: "fixture-model".into(),
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");
        semantic
            .record_file_hash("src/gone.rs", "dead")
            .expect("hash");
        let mut gone = chunk("old");
        gone.file_path = "src/gone.rs".to_string();
        semantic
            .index_chunks_batched(vec![gone], vec![vec![1.0_f32, 0.0, 0.0]])
            .expect("insert");
        let rows_before = count_snippet_embedding_rows(&storage).expect("count");
        assert_eq!(rows_before, 1);
        storage.shutdown();
    }

    let dump = tmp.path().join("dry-run.json");
    let config = Config {
        local_model: LocalModelConfig {
            dimensions: 3,
            embedding_model: "other-model".into(),
            disable_hnsw: true,
            ..Default::default()
        },
        ..Default::default()
    };
    execute_semantic_dry_run(&layout, &config, None, Some(dump.clone())).expect("dry-run");
    let raw = std::fs::read_to_string(&dump).expect("read dump");
    let v: serde_json::Value = serde_json::from_str(&raw).expect("json");
    assert_eq!(v["embedding_model_source"], "config");
    assert_eq!(v["embedding_model"], "other-model");
    assert_eq!(v["dimension_mismatch"], false);
    assert_eq!(v["current_vector_count"], 1);
    assert_eq!(v["stored_vector_file_count"], 1);
    assert!(v["orphaned_hash_count"].as_u64().unwrap() >= 1);
    assert!(v["orphaned_vector_file_count"].as_u64().unwrap() >= 1);
    assert!(v.get("kind").is_none());
    assert!(v.get("schemaVersion").is_none());
    assert!(v.get("stored_dimensions").is_some());

    let ro = CozoStorage::new_read_only(cozo_path.as_std_path()).expect("ro");
    assert_eq!(
        count_snippet_embedding_rows(&ro).expect("after"),
        1,
        "dry-run must not drop snippet_embedding"
    );
    let relations = ro.get_relations().expect("relations");
    assert!(relations.iter().any(|r| r == "semantic_file_hash"));
}

#[test]
fn semantic_dry_run_dimension_mismatch_does_not_recreate() {
    use crate::config::model::LocalModelConfig;
    use crate::semantic::SemanticDiscovery;
    use crate::semantic::vector_store::count_snippet_embedding_rows;
    use crate::state::layout::Layout;
    use crate::state::storage_cozo::CozoStorage;
    use camino::Utf8PathBuf;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8");
    std::fs::create_dir_all(tmp.path().join("src")).expect("mkdir");
    std::fs::write(tmp.path().join("src/lib.rs"), "fn current() {}\n").expect("write");
    let layout = Layout::new(&root);
    layout.ensure_state_dir().expect("state");
    let cozo_path = layout.state_subdir().join("ledger.cozo");
    {
        let storage = CozoStorage::new(cozo_path.as_std_path()).expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");
        semantic
            .record_file_hash("src/lib.rs", "hash")
            .expect("hash");
        semantic
            .index_chunks_batched(vec![chunk("f")], vec![vec![1.0_f32, 0.0, 0.0]])
            .expect("insert");
        storage.shutdown();
    }

    let dump = tmp.path().join("dry-run.json");
    let config = Config {
        local_model: LocalModelConfig {
            dimensions: 384,
            disable_hnsw: true,
            ..Default::default()
        },
        ..Default::default()
    };
    execute_semantic_dry_run(&layout, &config, None, Some(dump.clone())).expect("dry-run");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&dump).expect("read")).expect("json");
    assert_eq!(v["dimension_mismatch"], true);
    assert_eq!(v["embedding_dimensions"], 384);
    assert_eq!(v["stored_dimensions"], 3);
    assert_eq!(v["current_vector_count"], 1);

    let ro = CozoStorage::new_read_only(cozo_path.as_std_path()).expect("ro");
    assert_eq!(count_snippet_embedding_rows(&ro).expect("after"), 1);
    assert_eq!(ro.snippet_embedding_dim().expect("dim"), Some(3));
}

#[test]
fn semantic_json_result_omits_zero_purge_and_false_hnsw() {
    let result = SemanticIndexJsonResult {
        schema_version: 1,
        mode: "incremental",
        reason: "auto-incremental",
        files_processed: 0,
        files_candidates: 3,
        chunks_embedded: 0,
        purged_foreign: None,
        up_to_date: true,
        hnsw_rebuilt: None,
        chunk_failed_files: None,
        chunk_failure_outcomes: None,
    };
    let s = serde_json::to_string(&result).expect("serialize");
    assert!(s.contains("\"schemaVersion\":1"));
    assert!(s.contains("\"upToDate\":true"));
    assert!(!s.contains("purgedForeign"));
    assert!(!s.contains("hnswRebuilt"));
    // Pure single object — no human prose.
    assert!(s.starts_with('{'));
    assert!(s.ends_with('}'));
}

#[test]
fn semantic_json_result_includes_purge_and_hnsw_when_set() {
    let result = SemanticIndexJsonResult {
        schema_version: 1,
        mode: "full",
        reason: "--full",
        files_processed: 2,
        files_candidates: 2,
        chunks_embedded: 10,
        purged_foreign: Some(3),
        up_to_date: false,
        hnsw_rebuilt: Some(true),
        chunk_failed_files: None,
        chunk_failure_outcomes: None,
    };
    let s = serde_json::to_string(&result).expect("serialize");
    assert!(s.contains("\"purgedForeign\":3"));
    assert!(s.contains("\"hnswRebuilt\":true"));
    assert!(s.contains("\"mode\":\"full\""));
}

/// DoD-1: unconfigured backend refuses before any semantic write.
#[test]
fn execute_semantic_index_refuses_when_unconfigured() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path");
    let layout = Layout::new(root);
    layout.ensure_state_dir().expect("state dir");
    let db_path = layout.state_subdir().join("ledger.db");
    let storage = StorageManager::init(db_path.as_std_path()).expect("storage init");

    // Default Config has empty embedding URL — not configured.
    let config = Config::default();
    assert!(
        !crate::embed::client::is_embedding_backend_configured(&config.local_model),
        "precondition: default config must be unconfigured"
    );

    let err = execute_semantic_index(&layout, storage, &config, false, false, None, false)
        .expect_err("must refuse when unconfigured");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("embedding backend") || msg.contains("base_url"),
        "error must name backend/config requirement: {msg}"
    );
    assert!(
        msg.contains("semantic-dry-run"),
        "error must point at dry-run inspect: {msg}"
    );
}

#[test]
fn dry_run_zero_configured_dims_is_unset() {
    assert_eq!(format_dimensions_label(0), "unset");
    assert_eq!(format_dimensions_label(768), "768");
    let unconfigured = crate::config::model::LocalModelConfig::default();
    assert!(
        !crate::embed::client::is_embedding_backend_configured(&unconfigured),
        "default config is unconfigured so preferred stays 0"
    );
    assert_eq!(preferred_embedding_dimensions(&unconfigured), 0);
    let configured = crate::config::model::LocalModelConfig {
        dimensions: 384,
        ..Default::default()
    };
    assert_eq!(preferred_embedding_dimensions(&configured), 384);
    let report = serde_json::json!({
        "embedding_dimensions": preferred_embedding_dimensions(&unconfigured),
    });
    assert_eq!(report["embedding_dimensions"], 0);
    assert_ne!(report["embedding_dimensions"], "unset");
}
