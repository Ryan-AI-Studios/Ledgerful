pub mod chunker;
pub mod concurrency;
pub mod embedder;
pub mod hotspots;
pub mod provenance;
pub mod vector_store;

pub use provenance::walk_repo_for_semantic_files;

use crate::config::model::{LocalModelConfig, SemanticConfig};
use crate::embed::client::is_embedding_backend_configured;
use crate::semantic::chunker::AstChunker;
use crate::semantic::embedder::SemanticEmbedder;
use crate::semantic::vector_store::VectorStore;
use crate::state::storage_cozo::CozoStorage;
use miette::Result;
use std::path::Path;

use serde::Serialize;

/// Orthogonal backend axis for semantic readiness (DoD-3).
/// Kept separate from `vector_count` so Ready+empty is expressible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendStatus {
    NotConfigured,
    Unreachable,
    Ready,
}

#[derive(Debug, Clone, Serialize)]
pub struct SemanticReadiness {
    /// Backend health axis (replaces collapsed `endpoint_available: bool`).
    pub backend_status: BackendStatus,
    pub model_name: String,
    pub dimensions: usize,
    pub vector_count: usize,
    /// Pre-existing all-zero / zero-length embedding rows (detect, never delete).
    pub zero_vector_count: usize,
    pub is_stale: bool,
    pub dimension_mismatch: bool,
}

/// Map a probe result + config into the backend status axis.
/// Shared so search and doctor cannot re-derive a third gate (spec §2.3).
pub fn backend_status_from_probe(
    config: &LocalModelConfig,
    probe: &std::result::Result<crate::embed::client::Dimensions, String>,
) -> BackendStatus {
    if !is_embedding_backend_configured(config) {
        return BackendStatus::NotConfigured;
    }
    match probe {
        Ok(dims) if dims.active => BackendStatus::Ready,
        Ok(_) => BackendStatus::NotConfigured,
        Err(_) => BackendStatus::Unreachable,
    }
}

/// Overlay stored-path staleness onto readiness using `layout.root` (0537).
///
/// Stats each distinct stored semantic path instead of walking the repository, so
/// per-query cost is `O(stored files)`. `is_stale` means a stored path no longer
/// exists on disk; a stored file that still exists but left the walk set (newly
/// ignored) is reported only by `index --check` / change-context. Never uses
/// `current_dir()`.
pub fn overlay_semantic_walk_stale(
    readiness: &mut SemanticReadiness,
    work_root: &Path,
    storage: &CozoStorage,
) {
    match provenance::collect_stored_path_orphans(work_root, Some(storage)) {
        Ok(o) => readiness.is_stale = o.is_stale(),
        Err(e) => tracing::warn!("semantic walk overlay failed: {e}"),
    }
}

/// 0614 D2: `cloud_policy_forbidden: …LEDGERFUL_NO_NETWORK.` when model
/// network access is refused (offline), so semantic diagnostics name it.
fn offline_refusal() -> Option<String> {
    crate::local_model::egress::check_offline()
        .err()
        .map(|refusal| refusal.to_string())
}

/// [`offline_refusal`] when an embedding endpoint is configured.
fn embed_offline_refusal(config: &LocalModelConfig) -> Option<String> {
    crate::embed::client::embedding_endpoint_url(config)?;
    offline_refusal()
}

/// User-facing readiness messages for `search --semantic` (DoD-4).
/// Distinct wording per state; never recommends `index --semantic` when
/// the backend is not configured.
pub fn semantic_readiness_messages(readiness: &SemanticReadiness) -> Vec<String> {
    let mut msgs = Vec::new();
    match readiness.backend_status {
        BackendStatus::NotConfigured => {
            msgs.push(
                "Embedding backend not configured. Set `local_model.base_url` (or \
                 `local_model.embedding_url`) to enable semantic search. Inspect with \
                 `ledgerful index --semantic-dry-run`."
                    .to_string(),
            );
        }
        BackendStatus::Unreachable => match offline_refusal() {
            // 0614 D2: refused before any connection; name the reason.
            Some(refusal) => {
                msgs.push(format!("Local embedding endpoint not contacted: {refusal}"))
            }
            None => msgs
                .push("Local embedding endpoint unreachable. Check your model server.".to_string()),
        },
        BackendStatus::Ready if readiness.vector_count == 0 => {
            msgs.push(
                "Semantic index is empty. Run `ledgerful index --semantic` to populate."
                    .to_string(),
            );
        }
        BackendStatus::Ready => {}
    }
    if readiness.dimension_mismatch {
        msgs.push(
            "Model/Index dimension mismatch (preferred vs stored width). The stored index was not modified. Set `local_model.dimensions` to match the stored embeddings or re-index after confirming the embedding model."
                .to_string(),
        );
    }
    if readiness.is_stale {
        msgs.push(
            "Semantic records include stored paths that no longer exist on disk. \
             Query ranking was not modified. After the embedding backend is Ready, \
             re-index with `ledgerful index --semantic`."
                .to_string(),
        );
    }
    if readiness.zero_vector_count > 0 {
        // Gate index --semantic remediation on Ready only. Under
        // NotConfigured / Unreachable, naming index alone reintroduces the
        // forbidden remedy (backend must be healthy before re-index helps).
        match readiness.backend_status {
            BackendStatus::Ready => {
                msgs.push(format!(
                    "{} zero-magnitude embedding row(s) detected in the vector store. \
                     Re-run `ledgerful index --semantic` to replace them \
                     (rows are not auto-deleted).",
                    readiness.zero_vector_count
                ));
            }
            BackendStatus::NotConfigured => {
                msgs.push(format!(
                    "{} zero-magnitude embedding row(s) detected in the vector store. \
                     Configure an embedding backend first (inspect with \
                     `ledgerful index --semantic-dry-run`); re-index only after the \
                     backend is ready (rows are not auto-deleted).",
                    readiness.zero_vector_count
                ));
            }
            BackendStatus::Unreachable => {
                msgs.push(format!(
                    "{} zero-magnitude embedding row(s) detected in the vector store. \
                     Restore the embedding endpoint, then re-index once it is reachable \
                     (rows are not auto-deleted).",
                    readiness.zero_vector_count
                ));
            }
        }
    }
    msgs
}

/// Fallback copy when semantic query **succeeded** with zero hits (DoD-4 / DoD-8).
/// Distinguishes "did not run usefully" from "ran, no matches".
///
/// Never use this for `query` `Err` under `BackendStatus::Ready` — that path
/// must use [`semantic_query_failure_message`] so a transient embed/store
/// failure is not claimed as "no matches".
pub fn semantic_empty_result_message(readiness: &SemanticReadiness) -> String {
    match readiness.backend_status {
        BackendStatus::NotConfigured => {
            "Semantic search did not run: embedding backend not configured. \
             Set `local_model.base_url` (or `local_model.embedding_url`). \
             Showing BM25 results."
                .to_string()
        }
        BackendStatus::Unreachable => match offline_refusal() {
            Some(refusal) => {
                format!("Semantic search did not run: {refusal} Showing BM25 results.")
            }
            None => "Semantic search did not run: embedding endpoint unreachable. \
                     Check your model server. Showing BM25 results."
                .to_string(),
        },
        BackendStatus::Ready if readiness.vector_count == 0 => {
            "Semantic index empty. Showing BM25 results. \
             Run `ledgerful index --semantic` to populate."
                .to_string()
        }
        BackendStatus::Ready => {
            "No relevant code snippets found semantically. Showing BM25 results.".to_string()
        }
    }
}

/// User-facing copy when semantic `query` returned `Err` (DoD-4 / DoD-8).
///
/// - **NotConfigured / Unreachable**: reuse "did not run" config wording (backend
///   was never usable; error is secondary).
/// - **Ready**: must say semantic search **failed** (include a short error),
///   never "no matches" / "no relevant". Mentions BM25 fallback when falling through.
pub fn semantic_query_failure_message(
    readiness: &SemanticReadiness,
    error: &dyn std::fmt::Display,
) -> String {
    match readiness.backend_status {
        BackendStatus::NotConfigured => {
            "Semantic search did not run: embedding backend not configured. \
             Set `local_model.base_url` (or `local_model.embedding_url`). \
             Showing BM25 results."
                .to_string()
        }
        BackendStatus::Unreachable => match offline_refusal() {
            Some(refusal) => {
                format!("Semantic search did not run: {refusal} Showing BM25 results.")
            }
            None => "Semantic search did not run: embedding endpoint unreachable. \
                     Check your model server. Showing BM25 results."
                .to_string(),
        },
        BackendStatus::Ready => {
            let detail = error.to_string();
            let first_line = detail
                .lines()
                .next()
                .filter(|l| !l.is_empty())
                .unwrap_or("unknown error");
            format!("Semantic search failed: {first_line}. Falling back to BM25 results.")
        }
    }
}

/// Copy for a query whose every hit lies outside this folder: the repository was
/// moved or renamed, or the state directory is shared.
pub fn semantic_foreign_index_message() -> &'static str {
    "The semantic index names files of another folder (was the repository moved or renamed?). \
     Run `ledgerful index --semantic` to index this folder. Showing BM25 results."
}

/// Pure decision for post-query messaging when there are no hits to display.
///
/// - `query_succeeded == true` → successful empty (use empty-result copy)
/// - `query_succeeded == false` → query/embed failed (use failure copy; never
///   Ready "no matches")
///
/// Extracted so command-level honesty is unit-testable without driving full CLI I/O.
pub fn semantic_no_results_message(
    readiness: &SemanticReadiness,
    query_succeeded: bool,
    error: Option<&str>,
) -> String {
    if query_succeeded {
        semantic_empty_result_message(readiness)
    } else {
        semantic_query_failure_message(readiness, &error.unwrap_or("unknown error"))
    }
}

/// Query-path embedding dimension: configured > probed > stored column.
/// Never guesses 384. `open_dim` is the width to open `VectorStore` with
/// (stored wins so a mismatch cannot HP3-drop the relation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryDimResolution {
    pub open_dim: Option<usize>,
    pub dimension_mismatch: bool,
    pub preferred: Option<usize>,
    pub stored: Option<usize>,
    pub stored_read_failed: bool,
}

/// The answer of the model server to a question. It also says whether the
/// server is ready and how wide its vectors are, so that a search sends one
/// request instead of three (0746).
#[derive(Debug, Clone)]
pub struct EmbeddedQuestion {
    pub(crate) vector: std::result::Result<Vec<f32>, String>,
    probe: std::result::Result<crate::embed::client::Dimensions, String>,
}

impl EmbeddedQuestion {
    pub fn ask(config: &LocalModelConfig, text: &str) -> Self {
        let vector = SemanticEmbedder::new(config.clone())
            .embed(text)
            .map_err(|error| error.to_string());
        let probe = match &vector {
            Ok(vector) => Ok(crate::embed::client::Dimensions {
                dimensions: vector.len(),
                model_name: config.embedding_model.clone(),
                active: !vector.is_empty(),
            }),
            // A server can refuse this text and still be ready.
            Err(_) => crate::embed::client::check_local_model(config),
        };
        Self { vector, probe }
    }

    pub fn backend_status(&self, config: &LocalModelConfig) -> BackendStatus {
        backend_status_from_probe(config, &self.probe)
    }
}

pub fn resolve_query_dimensions(
    config: &LocalModelConfig,
    storage: &CozoStorage,
) -> QueryDimResolution {
    resolve_dimensions(config, storage, || {
        crate::embed::client::check_local_model(config)
    })
}

/// As [`resolve_query_dimensions`], with the width of an answer that is there.
pub(crate) fn resolve_question_dimensions(
    config: &LocalModelConfig,
    storage: &CozoStorage,
    question: &EmbeddedQuestion,
) -> QueryDimResolution {
    resolve_dimensions(config, storage, || question.probe.clone())
}

fn resolve_dimensions(
    config: &LocalModelConfig,
    storage: &CozoStorage,
    probe: impl FnOnce() -> std::result::Result<crate::embed::client::Dimensions, String>,
) -> QueryDimResolution {
    let (stored, stored_read_failed) = match storage.snippet_embedding_dim() {
        Ok(d) => (d, false),
        Err(_) => (None, true),
    };
    let configured = (config.dimensions > 0).then_some(config.dimensions);
    let probed = if is_embedding_backend_configured(config) {
        match probe() {
            Ok(d) if d.dimensions > 0 => Some(d.dimensions),
            _ => None,
        }
    } else {
        None
    };
    let preferred = configured.or(probed);
    let dimension_mismatch = match (preferred, stored) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    };
    // Never open with preferred when stored-dim read failed (would HP3-drop).
    let open_dim = if stored_read_failed {
        None
    } else {
        stored.or(preferred)
    };
    QueryDimResolution {
        open_dim,
        dimension_mismatch,
        preferred,
        stored,
        stored_read_failed,
    }
}

pub struct SemanticDiscovery<'a> {
    pub embedder: SemanticEmbedder,
    vector_store: VectorStore<'a>,
    config: LocalModelConfig,
    query_mismatch: bool,
    question: Option<EmbeddedQuestion>,
}

impl<'a> SemanticDiscovery<'a> {
    pub fn new(config: LocalModelConfig, storage: &'a CozoStorage) -> Result<Self> {
        Self::new_with_semantic_config(config, SemanticConfig::default(), storage)
    }

    pub fn new_with_semantic_config(
        config: LocalModelConfig,
        semantic_config: SemanticConfig,
        storage: &'a CozoStorage,
    ) -> Result<Self> {
        let resolved = resolve_query_dimensions(&config, storage);
        Self::open(config, semantic_config, storage, resolved, None)
    }

    /// Open for one question whose embedding is there already. Readiness and
    /// [`Self::query_question`] send no further request.
    pub fn for_question(
        config: LocalModelConfig,
        storage: &'a CozoStorage,
        question: EmbeddedQuestion,
    ) -> Result<Self> {
        let resolved = resolve_question_dimensions(&config, storage, &question);
        let semantic_config = SemanticConfig::default();
        Self::open(config, semantic_config, storage, resolved, Some(question))
    }

    fn open(
        mut config: LocalModelConfig,
        semantic_config: SemanticConfig,
        storage: &'a CozoStorage,
        resolved: QueryDimResolution,
        question: Option<EmbeddedQuestion>,
    ) -> Result<Self> {
        if resolved.stored_read_failed {
            return Err(miette::miette!(
                "Could not read stored snippet_embedding dimension; refusing to open the vector store (index not modified)."
            ));
        }
        let dim = match resolved.open_dim {
            Some(d) if d > 0 => d,
            _ => {
                // 0614 D2: the probe was refused, not empty — name the reason.
                if let Some(refusal) = embed_offline_refusal(&config) {
                    return Err(miette::miette!(
                        "{refusal} The embedding dimension probe was not run."
                    ));
                }
                return Err(miette::miette!(
                    "Cannot create snippet_embedding with dimension 0. Set `local_model.dimensions` (nomic-embed-text is 768) or ensure the embedding probe returns a non-zero size. Inspect with `ledgerful index --semantic-dry-run`."
                ));
            }
        };
        config.dimensions = dim;
        let skip_hnsw = config.disable_hnsw;
        tracing::debug!("Initializing VectorStore with {dim} dimensions");
        let embedder = SemanticEmbedder::new(config.clone());
        let vector_store = VectorStore::new_with_hnsw_threshold(
            storage,
            dim,
            skip_hnsw,
            semantic_config.hnsw_rebuild_threshold(),
        )?;
        Ok(Self {
            embedder,
            vector_store,
            config,
            query_mismatch: resolved.dimension_mismatch,
            question,
        })
    }

    /// Index-only open at **preferred** width (configured > probed).
    /// Query/Ask keep [`Self::new_with_semantic_config`] (stored preferred).
    ///
    /// When stored width differs or the stored dim is unreadable, opening at
    /// preferred recreates `snippet_embedding` (existing schema wipe) and
    /// truncates `semantic_file_hash`. Same-width index does not purge hashes.
    /// Returns `(discovery, recreated)` so the CLI can WARN on human paths.
    pub fn new_for_index(
        mut config: LocalModelConfig,
        semantic_config: SemanticConfig,
        storage: &'a CozoStorage,
    ) -> Result<(Self, bool)> {
        let resolved = resolve_query_dimensions(&config, storage);
        let dim = match resolved.preferred {
            Some(d) if d > 0 => d,
            _ => {
                // 0614 D2: the probe was refused, not empty — name the reason.
                if let Some(refusal) = embed_offline_refusal(&config) {
                    return Err(miette::miette!(
                        "{refusal} The embedding dimension probe was not run."
                    ));
                }
                return Err(miette::miette!(
                    "Cannot create snippet_embedding with dimension 0. Set `local_model.dimensions` (nomic-embed-text is 768) or ensure the embedding probe returns a non-zero size. Inspect with `ledgerful index --semantic-dry-run`."
                ));
            }
        };
        let recreated =
            resolved.stored_read_failed || resolved.stored.is_some_and(|stored| stored != dim);
        config.dimensions = dim;
        let skip_hnsw = config.disable_hnsw;
        tracing::debug!("Initializing VectorStore for index at {dim} dimensions");
        let embedder = SemanticEmbedder::new(config.clone());
        let vector_store = VectorStore::new_with_hnsw_threshold(
            storage,
            dim,
            skip_hnsw,
            semantic_config.hnsw_rebuild_threshold(),
        )?;
        vector_store.refresh_older_indexes()?;
        let this = Self {
            embedder,
            vector_store,
            config,
            query_mismatch: resolved.dimension_mismatch,
            question: None,
        };
        if recreated {
            this.ensure_file_hash_schema()?;
            this.purge_all_file_hashes()?;
        }
        Ok((this, recreated))
    }

    pub fn check_readiness(&self) -> Result<SemanticReadiness> {
        let probe = match &self.question {
            Some(question) => question.probe.clone(),
            None => crate::embed::client::check_local_model(&self.config),
        };
        let backend_status = backend_status_from_probe(&self.config, &probe);
        let model_name = probe
            .as_ref()
            .map(|d| {
                if d.model_name.is_empty() {
                    self.config.embedding_model.clone()
                } else {
                    d.model_name.clone()
                }
            })
            .unwrap_or_else(|_| self.config.embedding_model.clone());
        let model_dims = probe.as_ref().map(|d| d.dimensions).unwrap_or(0);

        let vector_count = self.vector_store.get_vector_count().unwrap_or(0);
        let zero_vector_count = self.vector_store.count_zero_vectors().unwrap_or(0);

        // Probe vs opened (stored-preferred) dim. `query_mismatch` covers
        // explicit config vs stored when the probe is absent.
        let dimension_mismatch = self.query_mismatch
            || (model_dims > 0
                && self.config.dimensions > 0
                && model_dims != self.config.dimensions);

        Ok(SemanticReadiness {
            backend_status,
            model_name,
            dimensions: self.config.dimensions,
            vector_count,
            zero_vector_count,
            is_stale: false, // Overlay at search/Ask with layout.root; this method does not walk.
            dimension_mismatch,
        })
    }

    /// Index one file under `work_root`, rewriting chunk keys to work-root-relative
    /// paths (0152 B1). Prefer this over calling the chunker + `index_chunks` with
    /// absolute `file_path` values.
    pub fn index_file(&self, work_root: &Path, path: &Path, content: &str) -> Result<()> {
        let (chunks, embeddings) = self.process_file(work_root, path, content)?;
        if !chunks.is_empty() {
            self.vector_store.index_chunks(chunks, embeddings)?;
        }
        Ok(())
    }

    /// Parse + embed one file, returning chunks with **work-root-relative** `file_path`
    /// keys (0152). Rejects paths outside `work_root`.
    pub fn process_file(
        &self,
        work_root: &Path,
        path: &Path,
        content: &str,
    ) -> Result<(Vec<crate::semantic::chunker::AstChunk>, Vec<Vec<f32>>)> {
        use crate::util::path::semantic_path_key;

        let path_key = semantic_path_key(work_root, path).map_err(|e| miette::miette!("{e}"))?;
        let mut chunks = AstChunker::chunk_file(path, content)?;
        for chunk in &mut chunks {
            chunk.file_path = path_key.clone();
        }
        if chunks.is_empty() {
            return Ok((vec![], vec![]));
        }

        let texts: Vec<String> = chunks.iter().map(|c| c.to_embedding_text()).collect();
        let text_refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();

        tracing::debug!("Embedding {} chunks for {}", chunks.len(), path.display());
        let embeddings = self.embedder.embed_batch(&text_refs)?;

        if !embeddings.is_empty() {
            tracing::debug!(
                "Received {} embeddings of dimension {}",
                embeddings.len(),
                embeddings[0].len()
            );
        }

        // Verify we got non-zero embeddings
        let zero_count = embeddings
            .iter()
            .filter(|v| v.iter().all(|&x| x == 0.0))
            .count();
        if zero_count > 0 {
            tracing::warn!(
                "Found {} zero-magnitude embeddings for {}",
                zero_count,
                path.display()
            );
        }

        Ok((chunks, embeddings))
    }

    pub fn index_chunks_batched(
        &self,
        chunks: Vec<crate::semantic::chunker::AstChunk>,
        embeddings: Vec<Vec<f32>>,
    ) -> Result<()> {
        self.vector_store.index_chunks(chunks, embeddings)
    }

    /// See [`VectorStore::rebuilds_index_for`].
    pub(crate) fn rebuilds_index_for(&self, new_rows: usize) -> bool {
        self.vector_store.rebuilds_index_for(new_rows)
    }

    pub(crate) fn drop_vector_index(&self) {
        self.vector_store.drop_hnsw_index();
    }

    pub(crate) fn build_vector_index(&self) -> Result<()> {
        self.vector_store.rebuild_hnsw_index()
    }

    /// See [`VectorStore::replace_files`].
    pub(crate) fn replace_files(
        &self,
        files: &[(String, String)],
        chunks: Vec<crate::semantic::chunker::AstChunk>,
        embeddings: Vec<Vec<f32>>,
    ) -> Result<bool> {
        self.vector_store.replace_files(files, chunks, embeddings)
    }

    // ── 0758: the mark of an unfinished `--full` ────────────────────────────

    /// What an unfinished `--full` must match to be continued. Stored vectors
    /// name no model, so the mark does.
    pub(crate) fn full_run_identity(&self) -> String {
        format!("{}:{}", self.config.dimensions, self.config.embedding_model)
    }

    fn has_meta(&self) -> Result<bool> {
        Ok(self
            .vector_store
            .storage_ref()
            .get_relations()?
            .iter()
            .any(|name| name == "cozo_meta"))
    }

    /// The identity of the `--full` that has not finished, if any.
    pub(crate) fn unfinished_full_run(&self) -> Result<Option<String>> {
        use cozo::DataValue;

        if !self.has_meta()? {
            return Ok(None);
        }
        let res = self
            .vector_store
            .storage_ref()
            .run_script("?[value] := *cozo_meta{key: 'semantic_full_run', value}")?;
        Ok(match res.rows.first().and_then(|row| row.first()) {
            Some(DataValue::Str(value)) => Some(value.to_string()),
            _ => None,
        })
    }

    /// Forget every file hash and set the mark, in one transaction: a mark
    /// beside old hashes would take old vectors for new ones.
    pub(crate) fn start_full_run(&self) -> Result<()> {
        use cozo::DataValue;
        use std::collections::BTreeMap;

        let mut scripts = vec![(
            "?[file_path, content_hash] := *semantic_file_hash{file_path, content_hash}\n\
             :rm semantic_file_hash {file_path, content_hash}",
            BTreeMap::new(),
        )];
        if self.has_meta()? {
            scripts.push((
                "?[key, value] <- [['semantic_full_run', $run]] :put cozo_meta",
                BTreeMap::from([("run".to_string(), DataValue::from(self.full_run_identity()))]),
            ));
        }
        self.vector_store.storage_ref().run_atomically(scripts)
    }

    pub(crate) fn clear_full_run(&self) -> Result<()> {
        if self.unfinished_full_run()?.is_some() {
            self.vector_store
                .storage_ref()
                .run_script("?[key] <- [['semantic_full_run']] :rm cozo_meta {key}")?;
        }
        Ok(())
    }

    /// Every stored `(path key, content hash)`.
    pub(crate) fn stored_file_hashes(&self) -> Result<std::collections::HashMap<String, String>> {
        use cozo::DataValue;

        let res = self.vector_store.storage_ref().run_script(
            "?[file_path, content_hash] := *semantic_file_hash{file_path, content_hash}",
        )?;
        Ok(res
            .rows
            .iter()
            .filter_map(|row| match (row.first(), row.get(1)) {
                (Some(DataValue::Str(path)), Some(DataValue::Str(hash))) => {
                    Some((path.to_string(), hash.to_string()))
                }
                _ => None,
            })
            .collect())
    }

    /// Embed + work-root-scoped query. Returns `(hits, filtered_foreign_count)`.
    /// Production SoT — callers must pass the active layout work root.
    pub fn query(
        &self,
        work_root: &std::path::Path,
        query_text: &str,
        k: usize,
    ) -> Result<crate::semantic::vector_store::ScopedQueryResult> {
        let query_vector = self.embedder.embed(query_text)?;
        self.vector_store.query_scoped(work_root, query_vector, k)
    }

    /// [`Self::query`] for the question of [`Self::for_question`].
    pub fn query_question(
        &self,
        work_root: &std::path::Path,
        k: usize,
    ) -> Result<crate::semantic::vector_store::ScopedQueryResult> {
        let question = self
            .question
            .as_ref()
            .ok_or_else(|| miette::miette!("No question was embedded"))?;
        let vector = question
            .vector
            .clone()
            .map_err(|error| miette::miette!("{error}"))?;
        self.vector_store.query_scoped(work_root, vector, k)
    }

    /// Unscoped raw vector query (tests). Prefer [`Self::query`] / `query_scoped` in production.
    pub fn query_raw(
        &self,
        query_vector: Vec<f32>,
        k: usize,
    ) -> Result<Vec<crate::semantic::vector_store::SemanticHit>> {
        self.vector_store.query(query_vector, k)
    }

    /// Work-root-scoped raw vector query (no embed).
    pub fn query_raw_scoped(
        &self,
        work_root: &std::path::Path,
        query_vector: Vec<f32>,
        k: usize,
    ) -> Result<crate::semantic::vector_store::ScopedQueryResult> {
        self.vector_store.query_scoped(work_root, query_vector, k)
    }

    pub fn get_vector_count(&self) -> Result<usize> {
        self.vector_store.get_vector_count()
    }

    pub fn remove_file_snippets(&self, file_path: &str) -> Result<()> {
        self.vector_store.remove_file_snippets(file_path)
    }

    // ── HP3: File-hash tracking for incremental semantic index ──────────────

    /// Ensure the `semantic_file_hash` relation exists in CozoDB.
    pub fn ensure_file_hash_schema(&self) -> Result<()> {
        let relations = self.vector_store.storage_ref().get_relations()?;
        if !relations.contains(&"semantic_file_hash".to_string()) {
            self.vector_store
                .storage_ref()
                .run_script(":create semantic_file_hash {file_path => content_hash: String}")?;
            tracing::debug!("Created semantic_file_hash relation for incremental tracking");
        }
        Ok(())
    }

    /// The stored content hash for work-root-relative `path_key`, if a row exists.
    ///
    /// Keys must be slash-normalized relative strings (see `util::path::semantic_path_key`).
    /// `Ok(None)` means the relation answered and holds no row for that key. `Err` means
    /// the lookup itself failed, so nothing is known about this row (0553): callers that
    /// delete rows must never treat it as a hash mismatch.
    pub fn stored_file_hash(&self, path_key: &str) -> Result<Option<String>> {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        let path_str = path_key.replace('\\', "/");
        let mut params = BTreeMap::new();
        params.insert("path".to_string(), DataValue::from(path_str.as_str()));
        // Parameterized key: hostile characters stay inert instead of entering the query.
        let res = self.vector_store.storage_ref().run_script_with_params(
            "?[content_hash] := *semantic_file_hash{file_path: $path, content_hash}",
            params,
            ScriptMutability::Immutable,
        )?;
        let Some(row) = res.rows.first() else {
            return Ok(None);
        };
        match row.first() {
            Some(cozo::DataValue::Str(stored)) => Ok(Some(stored.to_string())),
            // `{file_path => content_hash: String}` makes this unreachable without
            // corruption; never read it as "no hash" (that would authorize deletion).
            other => Err(miette::miette!(
                "Unexpected stored semantic hash value for {path_str}: {other:?}"
            )),
        }
    }

    /// Tri-state freshness for work-root-relative `path_key` (0553).
    ///
    /// `Ok(true)` - the stored hash matches `hash`; `Ok(false)` - a different hash or no
    /// row at all; `Err` - the lookup failed and nothing is known. Keys must be
    /// slash-normalized relative strings (see `util::path::semantic_path_key`).
    pub fn is_file_hash_current(&self, path_key: &str, hash: &str) -> Result<bool> {
        Ok(self
            .stored_file_hash(path_key)?
            .is_some_and(|stored| stored == hash))
    }

    /// Returns `true` if `snippet_embedding` has at least one row for work-root-relative
    /// `path_key` (0161 C1 companion: hash-current alone must not skip empty snippets).
    pub fn file_has_snippets(&self, path_key: &str) -> bool {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        let path_str = path_key.replace('\\', "/");
        let mut params = BTreeMap::new();
        params.insert("path".to_string(), DataValue::from(path_str.as_str()));
        // Parameterized path key — same honesty requirement as remove_file_snippets.
        let script = "\
            paths[file_path] := file_path = $path\n\
            ?[file_path] := paths[file_path], *snippet_embedding{file_path}";
        match self.vector_store.storage_ref().run_script_with_params(
            script,
            params,
            ScriptMutability::Immutable,
        ) {
            Ok(res) => !res.rows.is_empty(),
            Err(_) => false,
        }
    }

    /// Upsert the content hash for work-root-relative `path_key` into `semantic_file_hash`.
    pub fn record_file_hash(&self, path_key: &str, hash: &str) -> Result<()> {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        let path_str = path_key.replace('\\', "/");
        let mut params = BTreeMap::new();
        params.insert(
            "data".to_string(),
            DataValue::from(vec![DataValue::from(vec![
                DataValue::from(path_str.as_str()),
                DataValue::from(hash),
            ])]),
        );
        self.vector_store.storage_ref().run_script_with_params(
            "?[file_path, content_hash] <- $data :put semantic_file_hash",
            params,
            ScriptMutability::Mutable,
        )?;
        Ok(())
    }

    /// Remove snippet embeddings for files that no longer exist under `repo_root`.
    /// Foreign absolute keys are also purged (defense in depth; dual purge is the primary path).
    /// Called before a full re-index to keep the vector store clean (HP3 pruning).
    pub fn prune_deleted_snippets(&self, repo_root: &std::path::Path) -> Result<()> {
        use crate::util::path::{path_is_under_work_root, resolve_under_work_root};

        // Fetch all indexed file paths
        let script = "?[file_path] := *snippet_embedding{file_path}";
        let res = self.vector_store.storage_ref().run_script(script);
        let res = match res {
            Ok(r) => r,
            Err(_) => return Ok(()), // relation may not exist yet
        };

        let mut pruned = 0usize;
        for row in res.rows {
            if let Some(cozo::DataValue::Str(fp)) = row.first() {
                let key = fp.as_ref();
                let should_remove = if !path_is_under_work_root(repo_root, key) {
                    true
                } else {
                    !resolve_under_work_root(repo_root, key).exists()
                };
                if should_remove {
                    self.vector_store.remove_file_snippets(key)?;
                    pruned += 1;
                }
            }
        }
        if pruned > 0 {
            tracing::debug!("Pruned snippets for {} deleted/foreign files", pruned);
        }
        Ok(())
    }

    /// Purge keys outside `work_root` from **both** `snippet_embedding` and
    /// `semantic_file_hash` (0152 dual-relation foreign purge).
    ///
    /// Returns the number of distinct path keys removed across both relations.
    /// Does not delete files on disk — Cozo rows only.
    pub fn purge_foreign_semantic_keys(&self, work_root: &std::path::Path) -> Result<u64> {
        use crate::util::path::path_is_under_work_root;
        use std::collections::BTreeSet;

        let mut foreign_keys: BTreeSet<String> = BTreeSet::new();

        for relation_script in [
            "?[file_path] := *snippet_embedding{file_path}",
            "?[file_path] := *semantic_file_hash{file_path}",
        ] {
            let res = match self.vector_store.storage_ref().run_script(relation_script) {
                Ok(r) => r,
                Err(_) => continue, // relation may not exist yet
            };
            for row in res.rows {
                if let Some(cozo::DataValue::Str(fp)) = row.first() {
                    let key = fp.to_string();
                    if !path_is_under_work_root(work_root, &key) {
                        foreign_keys.insert(key);
                    }
                }
            }
        }

        // Count only keys for which at least one relation remove succeeded (or
        // both were no-ops after a successful attempt). Do not announce
        // pre-delete sizes as purged if Cozo removes failed (Codex R2 P3).
        let mut purged = 0u64;
        for key in &foreign_keys {
            let snippet_ok = match self.vector_store.remove_file_snippets(key) {
                Ok(()) => true,
                Err(e) => {
                    tracing::debug!("Foreign snippet purge for '{key}' (may be hash-only): {e}");
                    false
                }
            };
            let hash_ok = match self.remove_file_hash(key) {
                Ok(()) => true,
                Err(e) => {
                    tracing::debug!("Foreign hash purge for '{key}': {e}");
                    false
                }
            };
            // Hash-only or snippet-only foreign keys still count when the
            // applicable relation remove succeeds; both-fail does not.
            if snippet_ok || hash_ok {
                purged += 1;
            }
        }

        if purged > 0 {
            tracing::debug!(
                "Purged {purged} semantic path key(s) outside work root from snippet_embedding + semantic_file_hash"
            );
        }
        Ok(purged)
    }

    /// Retrieve all file paths currently tracked in `semantic_file_hash`.
    pub fn get_tracked_files(&self) -> Result<Vec<String>> {
        let script = "?[file_path] := *semantic_file_hash{file_path}";
        let res = self.vector_store.storage_ref().run_script(script);
        let res = match res {
            Ok(r) => r,
            Err(_) => return Ok(vec![]), // relation may not exist yet
        };
        let mut files = Vec::new();
        for row in res.rows {
            if let Some(cozo::DataValue::Str(fp)) = row.first() {
                files.push(fp.to_string());
            }
        }
        files.sort();
        Ok(files)
    }

    /// Remove the content hash for `file_path` from `semantic_file_hash`.
    ///
    /// Parameterized path key (same honesty requirement as
    /// [`VectorStore::remove_file_snippets`]) so apostrophes in keys do not
    /// break dual-relation foreign purge.
    pub fn remove_file_hash(&self, file_path: &str) -> Result<()> {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        let path_normalized = file_path.replace('\\', "/");
        let mut params = BTreeMap::new();
        params.insert(
            "path".to_string(),
            DataValue::from(path_normalized.as_str()),
        );
        let script = "\
            paths[file_path] := file_path = $path\n\
            ?[file_path, content_hash] := paths[file_path], *semantic_file_hash{file_path, content_hash}\n\
            :rm semantic_file_hash {file_path, content_hash}";
        self.vector_store.storage_ref().run_script_with_params(
            script,
            params,
            ScriptMutability::Mutable,
        )?;
        Ok(())
    }

    /// Drop every `semantic_file_hash` row (width recreate / unreadable stored dim).
    fn purge_all_file_hashes(&self) -> Result<()> {
        let relations = self.vector_store.storage_ref().get_relations()?;
        if !relations.contains(&"semantic_file_hash".to_string()) {
            return Ok(());
        }
        self.vector_store.storage_ref().run_script(
            "?[file_path, content_hash] := *semantic_file_hash{file_path, content_hash}\n\
             :rm semantic_file_hash {file_path, content_hash}",
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::LocalModelConfig;

    #[test]
    fn backend_status_not_configured_when_url_empty() {
        let config = LocalModelConfig::default();
        let probe = Ok(crate::embed::client::Dimensions {
            dimensions: 0,
            model_name: String::new(),
            active: false,
        });
        assert_eq!(
            backend_status_from_probe(&config, &probe),
            BackendStatus::NotConfigured
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn backend_status_unreachable_on_probe_err() {
        let config = LocalModelConfig {
            base_url: "http://127.0.0.1:9".to_string(),
            embedding_model: "test".to_string(),
            ..Default::default()
        };
        let probe = Err("unreachable".to_string());
        assert_eq!(
            backend_status_from_probe(&config, &probe),
            BackendStatus::Unreachable
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn backend_status_ready_when_active() {
        let config = LocalModelConfig {
            base_url: "http://127.0.0.1:8083".to_string(),
            embedding_model: "nomic".to_string(),
            dimensions: 768,
            ..Default::default()
        };
        let probe = Ok(crate::embed::client::Dimensions {
            dimensions: 768,
            model_name: "nomic".to_string(),
            active: true,
        });
        assert_eq!(
            backend_status_from_probe(&config, &probe),
            BackendStatus::Ready
        );
    }

    /// DoD-3: Ready + empty index is expressible (orthogonal axes).
    #[test]
    #[serial_test::serial(env)]
    fn readiness_ready_and_empty_is_expressible() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            // No URL → NotConfigured for real probe; we assert the struct shape
            // by constructing SemanticReadiness directly for the Ready+empty case.
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        let readiness = semantic.check_readiness().expect("readiness");
        // Default install: NotConfigured + vector_count == 0
        assert_eq!(readiness.backend_status, BackendStatus::NotConfigured);
        assert_eq!(readiness.vector_count, 0);

        // The combination the flat enum could not express:
        let ready_empty = SemanticReadiness {
            backend_status: BackendStatus::Ready,
            model_name: "nomic".to_string(),
            dimensions: 768,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        assert_eq!(ready_empty.backend_status, BackendStatus::Ready);
        assert_eq!(ready_empty.vector_count, 0);
        let msgs = semantic_readiness_messages(&ready_empty);
        assert!(
            msgs.iter().any(|m| m.contains("index --semantic")),
            "Ready+empty must recommend index --semantic: {msgs:?}"
        );
    }

    /// DoD-4: NotConfigured message never suggests index --semantic.
    #[test]
    #[serial_test::serial(env)]
    fn readiness_messages_not_configured_never_suggests_index_semantic() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::NotConfigured,
            model_name: String::new(),
            dimensions: 0,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msgs = semantic_readiness_messages(&readiness);
        assert!(!msgs.is_empty(), "NotConfigured must emit a message");
        for msg in &msgs {
            assert!(
                !recommends_semantic_index(msg),
                "must never recommend index --semantic when unconfigured: {msg}"
            );
            assert!(
                msg.contains("semantic-dry-run") || msg.contains("base_url"),
                "must name config key or dry-run: {msg}"
            );
        }
        let empty = semantic_empty_result_message(&readiness);
        assert!(
            !recommends_semantic_index(&empty),
            "empty-result path must not recommend index --semantic: {empty}"
        );
        assert!(
            empty.contains("did not run"),
            "must distinguish absence of run: {empty}"
        );
    }

    /// DoD-4: Unreachable message.
    #[test]
    #[serial_test::serial(env)]
    fn readiness_messages_unreachable() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::Unreachable,
            model_name: "nomic".to_string(),
            dimensions: 768,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msgs = semantic_readiness_messages(&readiness);
        assert!(
            msgs.iter()
                .any(|m| m.contains("unreachable") || m.contains("model server")),
            "Unreachable must mention server: {msgs:?}"
        );
        assert!(
            msgs.iter().all(|m| !recommends_semantic_index(m)),
            "Unreachable must not recommend index when endpoint is down: {msgs:?}"
        );
    }

    /// True if message recommends *populating* via `index --semantic`.
    /// Mentions of `--semantic-dry-run` alone do not count.
    fn recommends_semantic_index(msg: &str) -> bool {
        // Strip dry-run mentions so substring checks don't false-positive.
        let scrubbed = msg
            .replace("semantic-dry-run", "")
            .replace("semantic_dry_run", "");
        scrubbed.contains("index --semantic")
    }

    /// DoD-4: dimension_mismatch message.
    #[test]
    fn readiness_messages_dimension_mismatch() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::Ready,
            model_name: "nomic".to_string(),
            dimensions: 384,
            vector_count: 10,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: true,
        };
        let msgs = semantic_readiness_messages(&readiness);
        assert!(
            msgs.iter()
                .any(|m| m.contains("dimension mismatch") || m.contains("Dimension")),
            "must report dimension mismatch: {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("was not modified") || m.contains("stored")),
            "query-path mismatch must not recommend update --migrate: {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| m.contains("update --migrate")),
            "query-path mismatch must not recommend update --migrate: {msgs:?}"
        );
    }

    /// DoD-4: Ready + non-empty has no "empty index" warning.
    #[test]
    fn readiness_messages_ready_populated_is_quiet() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::Ready,
            model_name: "nomic".to_string(),
            dimensions: 768,
            vector_count: 42,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msgs = semantic_readiness_messages(&readiness);
        assert!(
            msgs.is_empty(),
            "healthy ready+populated must be silent: {msgs:?}"
        );
        let empty = semantic_empty_result_message(&readiness);
        assert!(
            empty.contains("No relevant") || empty.contains("no relevant"),
            "must distinguish ran-but-no-matches: {empty}"
        );
        assert!(
            !empty.contains("did not run"),
            "populated ready must not claim did-not-run: {empty}"
        );
    }

    /// DoD-7: zero_vector_count surfaces a named remediation without auto-delete.
    #[test]
    fn readiness_messages_zero_vector_report() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::Ready,
            model_name: "nomic".to_string(),
            dimensions: 768,
            vector_count: 10,
            zero_vector_count: 3,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msgs = semantic_readiness_messages(&readiness);
        assert!(
            msgs.iter()
                .any(|m| m.contains("3") && m.contains("zero-magnitude")),
            "must report zero-vector count: {msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| m.contains("not auto-deleted")),
            "must state non-deletion: {msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| recommends_semantic_index(m)),
            "Ready + zeros may recommend index --semantic: {msgs:?}"
        );
    }

    /// NotConfigured + zero rows must not recommend bare `index --semantic`.
    #[test]
    #[serial_test::serial(env)]
    fn readiness_messages_zero_vector_not_configured_no_index_remedy() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::NotConfigured,
            model_name: String::new(),
            dimensions: 0,
            vector_count: 5,
            zero_vector_count: 2,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msgs = semantic_readiness_messages(&readiness);
        assert!(
            msgs.iter()
                .any(|m| m.contains("2") && m.contains("zero-magnitude")),
            "must report zero-vector count: {msgs:?}"
        );
        assert!(
            msgs.iter().all(|m| !recommends_semantic_index(m)),
            "NotConfigured + zeros must not recommend index --semantic: {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("semantic-dry-run") || m.contains("base_url")),
            "must point at config/dry-run first: {msgs:?}"
        );
    }

    /// Unreachable + zero rows must not recommend bare `index --semantic`.
    #[test]
    #[serial_test::serial(env)]
    fn readiness_messages_zero_vector_unreachable_no_index_remedy() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::Unreachable,
            model_name: "nomic".to_string(),
            dimensions: 768,
            vector_count: 5,
            zero_vector_count: 1,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msgs = semantic_readiness_messages(&readiness);
        assert!(
            msgs.iter().any(|m| m.contains("zero-magnitude")),
            "must report zero-vector count: {msgs:?}"
        );
        assert!(
            msgs.iter().all(|m| !recommends_semantic_index(m)),
            "Unreachable + zeros must not recommend index --semantic: {msgs:?}"
        );
    }

    fn ready_populated() -> SemanticReadiness {
        SemanticReadiness {
            backend_status: BackendStatus::Ready,
            model_name: "nomic".to_string(),
            dimensions: 768,
            vector_count: 42,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        }
    }

    /// Codex R1 / DoD-4: Ready + query Err must never use "no matches" empty copy.
    #[test]
    fn query_failure_message_ready_says_failed_not_no_matches() {
        let readiness = ready_populated();
        let msg = semantic_query_failure_message(&readiness, &"embed HTTP 503");
        assert!(
            msg.to_lowercase().contains("fail"),
            "Ready failure must say failed: {msg}"
        );
        assert!(
            !msg.to_lowercase().contains("no relevant"),
            "Ready failure must not claim no matches: {msg}"
        );
        assert!(
            !msg.contains("did not run"),
            "Ready failure is not a config skip: {msg}"
        );
        assert!(
            msg.contains("embed HTTP 503"),
            "must include short error detail: {msg}"
        );
        assert!(msg.contains("BM25"), "must mention BM25 fallback: {msg}");
    }

    /// NotConfigured query Err reuses did-not-run wording (config-related).
    #[test]
    #[serial_test::serial(env)]
    fn query_failure_message_not_configured_did_not_run() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::NotConfigured,
            model_name: String::new(),
            dimensions: 0,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msg = semantic_query_failure_message(&readiness, &"embedding backend not configured");
        assert!(
            msg.contains("did not run"),
            "NotConfigured Err reuses did-not-run: {msg}"
        );
        assert!(
            !msg.to_lowercase().contains("no relevant"),
            "must not claim no matches: {msg}"
        );
        assert!(!recommends_semantic_index(&msg));
    }

    /// Unreachable query Err reuses did-not-run wording.
    #[test]
    #[serial_test::serial(env)]
    fn query_failure_message_unreachable_did_not_run() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::Unreachable,
            model_name: "nomic".to_string(),
            dimensions: 768,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        let msg = semantic_query_failure_message(&readiness, &"connection refused");
        assert!(
            msg.contains("did not run") || msg.contains("unreachable"),
            "Unreachable Err reuses config-path wording: {msg}"
        );
        assert!(!msg.to_lowercase().contains("no relevant"));
    }

    /// Pure decision: Ready + Err → failure message; Ready + Ok empty → no-matches.
    #[test]
    fn no_results_message_ready_err_vs_empty_success() {
        let readiness = ready_populated();

        let on_err = semantic_no_results_message(&readiness, false, Some("store timeout"));
        assert!(
            on_err.to_lowercase().contains("fail"),
            "Err path under Ready must use failure copy: {on_err}"
        );
        assert!(
            !on_err.to_lowercase().contains("no relevant"),
            "Err path must not use empty-result Ready wording: {on_err}"
        );
        assert!(on_err.contains("store timeout"), "{on_err}");

        let on_empty_ok = semantic_no_results_message(&readiness, true, None);
        assert!(
            on_empty_ok.contains("No relevant") || on_empty_ok.contains("no relevant"),
            "Ok([]) under Ready uses no-matches copy: {on_empty_ok}"
        );
        assert!(
            !on_empty_ok.to_lowercase().contains("fail"),
            "successful empty must not say failed: {on_empty_ok}"
        );
    }

    /// NotConfigured empty success and Err both avoid "no relevant".
    #[test]
    fn no_results_message_unconfigured_never_no_matches() {
        let readiness = SemanticReadiness {
            backend_status: BackendStatus::NotConfigured,
            model_name: String::new(),
            dimensions: 0,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        for succeeded in [true, false] {
            let msg = semantic_no_results_message(&readiness, succeeded, Some("no backend"));
            assert!(
                msg.contains("did not run"),
                "unconfigured must say did not run (succeeded={succeeded}): {msg}"
            );
            assert!(
                !msg.to_lowercase().contains("no relevant"),
                "unconfigured must not claim no matches (succeeded={succeeded}): {msg}"
            );
        }
    }

    /// 0161 C1 companion: hash-current + zero snippets → file_has_snippets false
    /// so incremental filter re-processes (orphan hash after dim-wipe).
    #[test]
    #[serial_test::serial(env)]
    fn file_has_snippets_false_when_hash_only_no_vectors() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");

        let path_key = "src/orphan.rs";
        semantic
            .record_file_hash(path_key, "deadbeef")
            .expect("record hash");
        assert!(
            semantic
                .is_file_hash_current(path_key, "deadbeef")
                .expect("hash lookup"),
            "hash must be current"
        );
        assert!(
            !semantic.file_has_snippets(path_key),
            "orphan hash with no snippet rows must not report snippets"
        );

        // After a real put, snippets should be visible.
        let chunk = crate::semantic::chunker::AstChunk {
            file_path: path_key.to_string(),
            name: "f".to_string(),
            qualified_name: None,
            kind: crate::index::symbols::SymbolKind::Function,
            content: "fn f() {}".to_string(),
            docstring: None,
            range: (0, 0),
            lines: (1, 1),
            offset: 0,
        };
        semantic
            .index_chunks_batched(vec![chunk], vec![vec![1.0_f32, 0.0, 0.0]])
            .expect("index chunk");
        assert!(
            semantic.file_has_snippets(path_key),
            "after put, file_has_snippets must be true"
        );
        assert!(
            !semantic.file_has_snippets("src/other.rs"),
            "unrelated path must not have snippets"
        );
    }

    /// 0553 DoD-3: an absent row is a known "no hash", not a lookup error.
    #[test]
    #[serial_test::serial(env)]
    fn stored_file_hash_absent_row_is_none() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");

        assert_eq!(
            semantic.stored_file_hash("src/absent.rs").expect("lookup"),
            None
        );
        assert!(
            !semantic
                .is_file_hash_current("src/absent.rs", "any")
                .expect("lookup")
        );
    }

    /// 0553 DoD-3: a failed query is `Err`, never "no hash" (which would clear rows).
    #[test]
    #[serial_test::serial(env)]
    fn stored_file_hash_missing_relation_is_err() {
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

        let err = semantic
            .stored_file_hash("src/a.rs")
            .expect_err("missing relation must be a lookup error");
        assert!(
            err.to_string().contains("CozoDB script error"),
            "error must name the failed query: {err}"
        );
        assert!(
            semantic.is_file_hash_current("src/a.rs", "hash").is_err(),
            "tri-state accessor must surface the same failure"
        );
    }

    /// 0553 DoD-3: the key is bound as a parameter, so quotes, backslashes
    /// (normalized) and control characters stay inert and cannot read another row.
    #[test]
    #[serial_test::serial(env)]
    fn stored_file_hash_binds_adversarial_keys() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");

        let quote_key = "a\"b.rs";
        let backslash_key = "a\\b.rs";
        let control_key = "a\u{0007}b.rs";
        let injection_probe = "x\" } ?[content_hash] := *semantic_file_hash{file_path: \"x";

        semantic
            .record_file_hash("a", "hash-prefix")
            .expect("record prefix");
        semantic
            .record_file_hash(quote_key, "hash-quote")
            .expect("record quote");
        semantic
            .record_file_hash(backslash_key, "hash-backslash")
            .expect("record backslash");
        semantic
            .record_file_hash(control_key, "hash-control")
            .expect("record control");

        assert_eq!(
            semantic.stored_file_hash(quote_key).expect("quote lookup"),
            Some("hash-quote".to_string())
        );
        assert_eq!(
            semantic.stored_file_hash("a").expect("prefix lookup"),
            Some("hash-prefix".to_string()),
            "quote key must not bleed into the shorter key"
        );
        assert_eq!(
            semantic
                .stored_file_hash(backslash_key)
                .expect("backslash lookup"),
            Some("hash-backslash".to_string())
        );
        assert_eq!(
            semantic.stored_file_hash("a/b.rs").expect("slash lookup"),
            Some("hash-backslash".to_string()),
            "backslash spelling is stored normalized"
        );
        assert_eq!(
            semantic
                .stored_file_hash(control_key)
                .expect("control lookup"),
            Some("hash-control".to_string())
        );
        assert_eq!(
            semantic
                .stored_file_hash(injection_probe)
                .expect("injection probe stays inert"),
            None
        );
        assert!(
            !semantic
                .is_file_hash_current(quote_key, "hash-backslash")
                .expect("tri-state")
        );
    }

    /// 0553 DoD-3: match -> `Ok(true)`, different/absent -> `Ok(false)`, failure -> `Err`.
    #[test]
    #[serial_test::serial(env)]
    fn is_file_hash_current_matches_tri_state() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");
        semantic
            .record_file_hash("src/a.rs", "hash-a")
            .expect("record hash");

        assert!(
            semantic
                .is_file_hash_current("src/a.rs", "hash-a")
                .expect("match")
        );
        assert!(
            !semantic
                .is_file_hash_current("src/a.rs", "hash-b")
                .expect("different hash")
        );
        assert!(
            !semantic
                .is_file_hash_current("src/absent.rs", "hash-a")
                .expect("absent row")
        );

        storage
            .run_script("::remove semantic_file_hash")
            .expect("drop hash relation");
        assert!(
            semantic.is_file_hash_current("src/a.rs", "hash-a").is_err(),
            "missing relation is a lookup failure, not a mismatch"
        );
    }

    /// 0161 Codex R1 / B7: dual-relation foreign purge removes absolute keys outside
    /// work root from both `snippet_embedding` and `semantic_file_hash`.
    /// Local relative warm keys survive so post-purge count can still warm-resolve.
    #[test]
    #[serial_test::serial(env)]
    fn purge_foreign_before_warm_removes_absolute_outside_root() {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");

        let work = tempfile::tempdir().expect("work root");
        let foreign = tempfile::tempdir().expect("foreign root");
        let work_root = work.path();

        // Local warm vector + hash (relative keys — keep).
        let local_key = "src/local.rs";
        let local_chunk = crate::semantic::chunker::AstChunk {
            file_path: local_key.to_string(),
            name: "local_fn".to_string(),
            qualified_name: None,
            kind: crate::index::symbols::SymbolKind::Function,
            content: "fn local_fn() {}".to_string(),
            docstring: None,
            range: (0, 0),
            lines: (1, 1),
            offset: 0,
        };
        semantic
            .index_chunks_batched(vec![local_chunk], vec![vec![1.0_f32, 0.0, 0.0]])
            .expect("index local");
        semantic
            .record_file_hash(local_key, "hash_local")
            .expect("hash local");

        // Foreign absolute poison in both relations (dogfood multi-root class).
        let foreign_key = foreign
            .path()
            .join("src")
            .join("poison.rs")
            .to_string_lossy()
            .replace('\\', "/");
        let mut params = BTreeMap::new();
        params.insert(
            "data".to_string(),
            DataValue::from(vec![DataValue::List(Box::new(vec![
                DataValue::from(foreign_key.as_str()),
                DataValue::from("poison_fn"),
                DataValue::from(0_i64),
                DataValue::Vec(Box::new(cozo::Vector::F32(vec![0.0_f32, 1.0, 0.0].into()))),
            ]))]),
        );
        storage
            .run_script_with_params(
                "?[file_path, name, line_offset, embedding] <- $data :put snippet_embedding",
                params,
                ScriptMutability::Mutable,
            )
            .expect("plant foreign embedding");
        semantic
            .record_file_hash(&foreign_key, "hash_foreign")
            .expect("plant foreign hash");

        assert!(
            semantic.get_vector_count().expect("count before") >= 2,
            "precondition: local + foreign vectors present"
        );
        assert!(
            semantic
                .is_file_hash_current(&foreign_key, "hash_foreign")
                .expect("hash lookup"),
            "precondition: foreign hash present"
        );

        // Production order: purge at start of BOTH modes BEFORE warm detection.
        let purged = semantic
            .purge_foreign_semantic_keys(work_root)
            .expect("purge");
        assert!(
            purged >= 1,
            "foreign absolute key must be purged (count={purged})"
        );

        // Foreign gone from both relations.
        assert!(
            !semantic.file_has_snippets(&foreign_key),
            "foreign snippet rows must be gone after purge"
        );
        assert!(
            !semantic
                .is_file_hash_current(&foreign_key, "hash_foreign")
                .expect("hash lookup"),
            "foreign hash row must be gone after purge"
        );
        assert!(
            !semantic
                .get_tracked_files()
                .expect("tracked")
                .iter()
                .any(|k| k == &foreign_key),
            "tracked files must not list foreign key"
        );

        // Local warm remains → post-purge count > 0 → auto-incremental.
        assert!(
            semantic.file_has_snippets(local_key),
            "local snippets must survive purge"
        );
        assert!(
            semantic
                .is_file_hash_current(local_key, "hash_local")
                .expect("hash lookup"),
            "local hash must survive purge"
        );
        let vector_count = semantic.get_vector_count().unwrap_or(0);
        assert!(
            vector_count >= 1,
            "post-purge warm SoT must still see local vectors (count={vector_count})"
        );
    }

    /// Companion: hash-only foreign key (no vectors) is still purged from
    /// `semantic_file_hash` so it cannot poison warm tracking.
    #[test]
    #[serial_test::serial(env)]
    fn purge_foreign_hash_only_key_removed() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");

        let work = tempfile::tempdir().expect("work root");
        let foreign = tempfile::tempdir().expect("foreign root");
        let foreign_key = foreign
            .path()
            .join("only_hash.rs")
            .to_string_lossy()
            .replace('\\', "/");

        semantic
            .record_file_hash(&foreign_key, "orphan_foreign_hash")
            .expect("plant hash-only foreign");
        assert!(
            semantic
                .is_file_hash_current(&foreign_key, "orphan_foreign_hash")
                .expect("hash lookup")
        );

        let purged = semantic
            .purge_foreign_semantic_keys(work.path())
            .expect("purge");
        assert_eq!(purged, 1, "hash-only foreign key counts as one purge");
        assert!(
            !semantic
                .is_file_hash_current(&foreign_key, "orphan_foreign_hash")
                .expect("hash lookup"),
            "hash-only foreign must be removed"
        );
        assert_eq!(
            semantic.get_vector_count().unwrap_or(0),
            0,
            "no vectors before or after"
        );
    }

    #[test]
    fn resolve_query_dimensions_prefers_stored_when_config_unset() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        VectorStore::new_without_hnsw(&storage, 768).expect("768 store");
        let config = LocalModelConfig {
            dimensions: 0,
            disable_hnsw: true,
            ..Default::default()
        };
        let resolved = resolve_query_dimensions(&config, &storage);
        assert_eq!(resolved.open_dim, Some(768));
        assert!(!resolved.dimension_mismatch);
        assert!(!resolved.stored_read_failed);
        assert_eq!(resolved.stored, Some(768));
    }

    #[test]
    fn resolve_query_dimensions_prefers_config_when_set_and_no_store() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 768,
            disable_hnsw: true,
            ..Default::default()
        };
        let resolved = resolve_query_dimensions(&config, &storage);
        assert_eq!(resolved.open_dim, Some(768));
        assert!(!resolved.dimension_mismatch);
    }

    #[test]
    #[serial_test::serial(env)]
    fn resolve_query_dimensions_mismatch_does_not_drop_relation() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        VectorStore::new_without_hnsw(&storage, 768).expect("768 store");
        let config = LocalModelConfig {
            dimensions: 384,
            disable_hnsw: true,
            ..Default::default()
        };
        let resolved = resolve_query_dimensions(&config, &storage);
        assert_eq!(resolved.open_dim, Some(768));
        assert!(resolved.dimension_mismatch);
        SemanticDiscovery::new(config, &storage).expect("open stored dim");
        assert_eq!(
            storage.snippet_embedding_dim().expect("dim"),
            Some(768),
            "writable new() must not HP3-drop 768 to 384"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn semantic_discovery_new_does_not_default_to_384() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 0,
            disable_hnsw: true,
            ..Default::default()
        };
        let err = match SemanticDiscovery::new(config, &storage) {
            Ok(_) => panic!("dim 0 must fail"),
            Err(e) => e,
        };
        let msg = format!("{err:#}");
        assert!(
            msg.contains("dimension 0"),
            "expected dimension 0 refusal, got: {msg}"
        );
        assert_eq!(storage.snippet_embedding_dim().expect("dim"), None);
    }

    fn sample_chunk(path: &str) -> crate::semantic::chunker::AstChunk {
        crate::semantic::chunker::AstChunk {
            file_path: path.to_string(),
            name: "f".to_string(),
            qualified_name: None,
            kind: crate::index::symbols::SymbolKind::Function,
            content: "fn f() {}".to_string(),
            docstring: None,
            range: (0, 0),
            lines: (1, 1),
            offset: 0,
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[allow(non_snake_case)]
    fn new_for_index__preferred_differs_from_stored__recreates_dim_and_purges_hashes() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config_768 = LocalModelConfig {
            dimensions: 768,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config_768, &storage).expect("open 768");
        semantic.ensure_file_hash_schema().expect("hash schema");
        let mut embedding = vec![0.0_f32; 768];
        embedding[0] = 1.0;
        semantic
            .index_chunks_batched(vec![sample_chunk("src/a.rs")], vec![embedding])
            .expect("insert 768");
        semantic
            .record_file_hash("src/a.rs", "hash-a")
            .expect("hash");
        assert_eq!(storage.snippet_embedding_dim().expect("dim"), Some(768));
        assert!(
            semantic
                .is_file_hash_current("src/a.rs", "hash-a")
                .expect("hash lookup")
        );

        let config_384 = LocalModelConfig {
            dimensions: 384,
            disable_hnsw: true,
            ..Default::default()
        };
        let (indexed, recreated) = SemanticDiscovery::new_for_index(
            config_384.clone(),
            SemanticConfig::default(),
            &storage,
        )
        .expect("index open 384");
        assert!(recreated, "width change must recreate");
        assert_eq!(
            storage.snippet_embedding_dim().expect("dim"),
            Some(384),
            "index path must persist preferred width"
        );
        assert!(
            indexed.get_tracked_files().expect("tracked").is_empty(),
            "width recreate must purge semantic_file_hash"
        );
        assert_eq!(
            indexed.get_vector_count().unwrap_or(usize::MAX),
            0,
            "width recreate must wipe stored vectors"
        );

        let query = SemanticDiscovery::new_with_semantic_config(
            config_384,
            SemanticConfig::default(),
            &storage,
        )
        .expect("query opens stored 384");
        assert_eq!(
            storage.snippet_embedding_dim().expect("dim"),
            Some(384),
            "query new() must not drop the recreated relation"
        );
        drop(query);
    }

    #[test]
    #[serial_test::serial(env)]
    #[allow(non_snake_case)]
    fn new_with_semantic_config__stored_differs_from_preferred__opens_stored_no_drop() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        VectorStore::new_without_hnsw(&storage, 768).expect("768 store");
        let config = LocalModelConfig {
            dimensions: 384,
            disable_hnsw: true,
            ..Default::default()
        };
        SemanticDiscovery::new_with_semantic_config(config, SemanticConfig::default(), &storage)
            .expect("open stored");
        assert_eq!(
            storage.snippet_embedding_dim().expect("dim"),
            Some(768),
            "query constructor must open stored 768 and not drop"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    #[allow(non_snake_case)]
    fn new_for_index__same_width__does_not_purge_hashes() {
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config.clone(), &storage).expect("open");
        semantic.ensure_file_hash_schema().expect("hash schema");
        semantic
            .index_chunks_batched(
                vec![sample_chunk("src/keep.rs")],
                vec![vec![1.0_f32, 0.0, 0.0]],
            )
            .expect("insert");
        semantic
            .record_file_hash("src/keep.rs", "keep-hash")
            .expect("hash");
        let (again, recreated) =
            SemanticDiscovery::new_for_index(config, SemanticConfig::default(), &storage)
                .expect("same width");
        assert!(!recreated);
        assert!(
            again
                .is_file_hash_current("src/keep.rs", "keep-hash")
                .expect("hash lookup")
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn check_readiness_stays_not_stale_when_store_has_orphans() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        std::fs::write(dir.path().join("src/lib.rs"), "fn f() {}\n").expect("write");
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");
        semantic
            .record_file_hash("src/gone.rs", "dead")
            .expect("hash");
        semantic
            .index_chunks_batched(
                vec![sample_chunk("src/gone.rs")],
                vec![vec![1.0_f32, 0.0, 0.0]],
            )
            .expect("insert");
        let readiness = semantic.check_readiness().expect("readiness");
        assert!(!readiness.is_stale);

        let mut overlay = readiness;
        overlay_semantic_walk_stale(&mut overlay, dir.path(), &storage);
        assert!(overlay.is_stale);
        let msgs = semantic_readiness_messages(&overlay);
        assert!(
            msgs.iter()
                .any(|m| m.contains("no longer exist on disk") && m.contains("index --semantic")),
            "stale overlay message: {msgs:?}"
        );
        assert!(
            msgs.iter().all(|m| !m.to_lowercase().contains("no matches")
                && !m.to_lowercase().contains("no relevant")),
            "stale message must not claim no matches: {msgs:?}"
        );
    }

    #[test]
    fn overlay_skips_walk_when_store_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        std::fs::write(dir.path().join("src/lib.rs"), "fn f() {}\n").expect("write");
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let mut readiness = SemanticReadiness {
            backend_status: BackendStatus::Ready,
            model_name: "nomic".into(),
            dimensions: 3,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        overlay_semantic_walk_stale(&mut readiness, dir.path(), &storage);
        assert!(!readiness.is_stale);
    }

    /// 0537 discriminator: a stored file under a walk-skip dir still exists, so the
    /// stat overlay is not stale, while the walk would call it an orphan.
    #[test]
    #[serial_test::serial(env)]
    fn overlay_stats_stored_paths_and_does_not_walk() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        std::fs::create_dir_all(dir.path().join(".agents")).expect("mkdir");
        std::fs::write(dir.path().join("src/lib.rs"), "fn f() {}\n").expect("write");
        std::fs::write(dir.path().join(".agents/skill.rs"), "fn g() {}\n").expect("write");
        let storage = CozoStorage::new_in_memory().expect("cozo");
        let config = LocalModelConfig {
            dimensions: 3,
            disable_hnsw: true,
            ..Default::default()
        };
        let semantic = SemanticDiscovery::new(config, &storage).expect("semantic");
        semantic.ensure_file_hash_schema().expect("hash schema");
        semantic.record_file_hash("src/lib.rs", "h1").expect("hash");
        semantic
            .record_file_hash(".agents/skill.rs", "h2")
            .expect("hash");
        let mut readiness = SemanticReadiness {
            backend_status: BackendStatus::Ready,
            model_name: "nomic".into(),
            dimensions: 3,
            vector_count: 0,
            zero_vector_count: 0,
            is_stale: false,
            dimension_mismatch: false,
        };
        overlay_semantic_walk_stale(&mut readiness, dir.path(), &storage);
        assert!(!readiness.is_stale);

        std::fs::remove_file(dir.path().join(".agents/skill.rs")).expect("rm");
        overlay_semantic_walk_stale(&mut readiness, dir.path(), &storage);
        assert!(readiness.is_stale);
    }
}
