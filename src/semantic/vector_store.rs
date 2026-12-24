use crate::embed::similarity::cosine_sim;
use crate::semantic::chunker::AstChunk;
use crate::state::storage_cozo::CozoStorage;
use cozo::{DataValue, Num};
use miette::{Result, miette};
use tracing::{debug, warn};

/// One semantic ranking hit: `(file_path, name, line_offset, cos_dist)`.
pub type SemanticHit = (String, String, usize, f32);

/// Scoped query result: ranked hits + count of foreign path keys filtered out.
pub type ScopedQueryResult = (Vec<SemanticHit>, u64);

pub struct VectorStore<'a> {
    storage: &'a CozoStorage,
    dim: usize,
    skip_hnsw: bool,
    hnsw_rebuild_threshold: usize,
}

/// Count embedding **rows** in `snippet_embedding` (cozo-redux bag aggregation; not distinct files).
///
/// Shared by `VectorStore::get_vector_count` and dry-run so the count script cannot diverge.
pub fn count_snippet_embedding_rows(storage: &CozoStorage) -> Result<usize> {
    let relations = storage.get_relations()?;
    if !relations.contains(&"snippet_embedding".to_string()) {
        return Ok(0);
    }
    let script = "?[count(file_path)] := *snippet_embedding{file_path}";
    let res = storage.run_script(script)?;
    if let Some(row) = res.rows.first()
        && let Some(DataValue::Num(Num::Int(count))) = row.first()
    {
        return Ok(*count as usize);
    }
    Ok(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HnswRefreshPlan {
    drop_before_put: bool,
    rebuild_after_put: bool,
}

impl HnswRefreshPlan {
    const DEFAULT_REBUILD_BATCH_THRESHOLD: usize =
        crate::config::model::DEFAULT_HNSW_REBUILD_THRESHOLD;

    #[cfg(test)]
    fn for_batch(batch_len: usize, skip_hnsw: bool) -> Self {
        Self::for_batch_with_threshold(batch_len, skip_hnsw, Self::DEFAULT_REBUILD_BATCH_THRESHOLD)
    }

    fn for_batch_with_threshold(
        batch_len: usize,
        skip_hnsw: bool,
        rebuild_threshold: usize,
    ) -> Self {
        if skip_hnsw {
            return Self {
                drop_before_put: false,
                rebuild_after_put: false,
            };
        }

        let rebuild = batch_len >= rebuild_threshold;
        Self {
            drop_before_put: rebuild,
            rebuild_after_put: rebuild,
        }
    }
}

/// `cozo_meta` key that names how the vector index was built.
const INDEX_BUILD_KEY: &str = "snippet_index_build";
/// Raise this when an existing vector index has to be built again. `2`: an
/// index changed row by row before cozo-redux `c762e717` keeps wrong link
/// counts (0743).
const INDEX_BUILD: &str = "2";

impl<'a> VectorStore<'a> {
    pub fn new(storage: &'a CozoStorage, dim: usize, skip_hnsw: bool) -> Result<Self> {
        Self::new_with_hnsw_threshold(
            storage,
            dim,
            skip_hnsw,
            HnswRefreshPlan::DEFAULT_REBUILD_BATCH_THRESHOLD,
        )
    }

    pub fn new_with_hnsw_threshold(
        storage: &'a CozoStorage,
        dim: usize,
        skip_hnsw: bool,
        hnsw_rebuild_threshold: usize,
    ) -> Result<Self> {
        if hnsw_rebuild_threshold == 0 {
            return Err(miette!("HNSW rebuild threshold must be > 0"));
        }
        if dim == 0 {
            return Err(miette!(
                "Cannot create snippet_embedding with dimension 0. Set `local_model.dimensions` (nomic-embed-text is 768) or ensure the embedding probe returns a non-zero size. Inspect with `ledgerful index --semantic-dry-run`."
            ));
        }
        let store = Self {
            storage,
            dim,
            skip_hnsw,
            hnsw_rebuild_threshold,
        };
        store.setup_schema()?;
        Ok(store)
    }

    /// Creates a VectorStore without building the HNSW index.
    /// Intended for testing the cos_dist fallback path and for environments
    /// where the index will be created separately (e.g., after migration).
    #[doc(hidden)]
    pub fn new_without_hnsw(storage: &'a CozoStorage, dim: usize) -> Result<Self> {
        if dim == 0 {
            return Err(miette!(
                "Cannot create snippet_embedding with dimension 0. Set `local_model.dimensions` (nomic-embed-text is 768) or ensure the embedding probe returns a non-zero size. Inspect with `ledgerful index --semantic-dry-run`."
            ));
        }
        let store = Self {
            storage,
            dim,
            skip_hnsw: true,
            hnsw_rebuild_threshold: HnswRefreshPlan::DEFAULT_REBUILD_BATCH_THRESHOLD,
        };
        store.setup_schema()?;
        Ok(store)
    }

    fn setup_schema(&self) -> Result<()> {
        self.setup_schema_inner(false)
    }

    fn setup_schema_inner(&self, already_recreated: bool) -> Result<()> {
        let relations = self.storage.get_relations()?;
        if !relations.contains(&"snippet_embedding".to_string()) {
            // RO Cozo (soft-open / search read path): do not :create schema.
            // Treat missing relation as empty store; callers surface honesty.
            if self.storage.is_read_only() {
                tracing::debug!("snippet_embedding missing and Cozo is read-only; skip :create");
                return Ok(());
            }
            let script = format!(
                ":create snippet_embedding {{file_path,name,line_offset=>embedding:<F32; {}>}}",
                self.dim
            );
            self.storage.run_script(&script)?;
            debug!(
                "Relation snippet_embedding created with {} dimensions",
                self.dim
            );

            if !self.skip_hnsw {
                self.rebuild_hnsw_index()?;
            }
        } else {
            // Verify existing dimension
            if let Err(e) = self
                .storage
                .verify_embedding_dimension("snippet_embedding", self.dim)
            {
                if self.storage.is_read_only() {
                    warn!("Dimension mismatch under read-only Cozo (cannot recreate schema): {e}");
                    return Ok(());
                }
                if already_recreated {
                    return Err(miette!(
                        "Failed to recreate snippet_embedding after dimension mismatch: {e}"
                    ));
                }
                warn!(
                    "Dimension mismatch or verification failed: {}. Clearing stale snippet embeddings.",
                    e
                );
                // HP3: must drop FTS + HNSW indices before dropping the relation.
                // Cozo uses `::remove` to drop a stored relation (`:drop` is a no-op here).
                // Only a store of an older release has the text index (0743).
                let indices = self.storage.get_indices("snippet_embedding")?;
                let has_text_index = indices.iter().any(|name| name == "fts_idx");
                for script in has_text_index
                    .then_some("::fts drop snippet_embedding:fts_idx")
                    .into_iter()
                    .chain([
                        "::hnsw drop snippet_embedding:snippet_idx",
                        "::remove snippet_embedding",
                    ])
                {
                    if let Err(e) = self.storage.run_script(script) {
                        warn!("Failed to run migration cleanup script: {script} — {e}");
                    }
                }
                return self.setup_schema_inner(true);
            }

            if self.storage.is_read_only() {
                return Ok(());
            }
            if !self.skip_hnsw {
                let indices = self.storage.get_indices("snippet_embedding")?;
                if !indices.iter().any(|name| name == "snippet_idx") {
                    self.rebuild_hnsw_index()?;
                }
            }
        }
        Ok(())
    }

    /// Bring the indexes of an older store up to date, once (0743). Only
    /// `index --semantic` calls this: a question must not wait for it.
    pub(crate) fn refresh_older_indexes(&self) -> Result<()> {
        let indices = self.storage.get_indices("snippet_embedding")?;
        // No query reads this text index; it only costs time.
        if indices.iter().any(|name| name == "fts_idx")
            && let Err(e) = self
                .storage
                .run_script("::fts drop snippet_embedding:fts_idx")
        {
            warn!("Failed to drop the unused snippet text index: {e}");
        }
        let has_meta = self
            .storage
            .get_relations()?
            .iter()
            .any(|name| name == "cozo_meta");
        if !self.skip_hnsw && has_meta && !self.index_build_is_current()? {
            self.rebuild_hnsw_index()?;
        }
        Ok(())
    }

    fn index_build_is_current(&self) -> Result<bool> {
        let res = self.storage.run_script(&format!(
            "?[value] := *cozo_meta{{key: '{INDEX_BUILD_KEY}', value}}"
        ))?;
        Ok(matches!(
            res.rows.first().and_then(|row| row.first()),
            Some(DataValue::Str(value)) if value.as_str() == INDEX_BUILD
        ))
    }

    /// Without the mark the next writer builds the index again, so a failure
    /// here is no error. A store without `cozo_meta` is left as it is: opening
    /// it reads the missing relation as an old schema.
    fn mark_index_build(&self) {
        let marked = self.storage.get_relations().and_then(|relations| {
            if relations.iter().any(|name| name == "cozo_meta") {
                self.storage.run_script(&format!(
                    "?[key, value] <- [['{INDEX_BUILD_KEY}', '{INDEX_BUILD}']] :put cozo_meta"
                ))?;
            }
            Ok(())
        });
        if let Err(e) = marked {
            warn!("Failed to record the vector index build: {e}");
        }
    }

    /// Count embedding **rows** in `snippet_embedding`.
    ///
    /// On cozo-redux, bag aggregation with no grouping vars yields the row count
    /// (not distinct `file_path` values).
    pub fn get_vector_count(&self) -> Result<usize> {
        count_snippet_embedding_rows(self.storage)
    }

    /// Count stored embeddings that are zero-length or all-zero (legacy junk).
    /// Read-only — never deletes (DoD-7).
    pub fn count_zero_vectors(&self) -> Result<usize> {
        let relations = self.storage.get_relations()?;
        if !relations.contains(&"snippet_embedding".to_string()) {
            return Ok(0);
        }
        let script = "?[file_path, name, line_offset, embedding] := *snippet_embedding{file_path, name, line_offset, embedding}";
        let res = self.storage.run_script(script)?;
        let mut count = 0usize;
        for row in res.rows {
            if let Some(DataValue::Vec(v)) = row.get(3) {
                let candidate: Vec<f32> = match &**v {
                    cozo::Vector::F32(vec) => vec.to_vec(),
                    cozo::Vector::F64(vec) => vec.iter().map(|&x| x as f32).collect(),
                };
                if candidate.is_empty() || is_all_zero(&candidate) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// Expose the underlying storage reference for HP3 hash-tracking helpers.
    pub fn storage_ref(&self) -> &CozoStorage {
        self.storage
    }

    /// Remove all `snippet_embedding` rows for `file_path` (HP3 pruning).
    ///
    /// Uses a parameterized path key (`$path`) so apostrophes and other special
    /// characters in keys are not string-interpolated into the Cozo script —
    /// required for dual-relation foreign purge honesty (0152 Codex R1 P2).
    pub fn remove_file_snippets(&self, file_path: &str) -> Result<()> {
        use cozo::ScriptMutability;
        use std::collections::BTreeMap;

        let path_str = file_path.replace('\\', "/");
        let mut params = BTreeMap::new();
        params.insert("path".to_string(), DataValue::from(path_str.as_str()));
        let script = "\
            paths[file_path] := file_path = $path\n\
            ?[file_path, name, line_offset] := paths[file_path], *snippet_embedding{file_path, name, line_offset}\n\
            :rm snippet_embedding {file_path, name, line_offset}";
        self.storage
            .run_script_with_params(script, params, ScriptMutability::Mutable)?;
        tracing::debug!("Pruned snippets for deleted file: {}", file_path);
        Ok(())
    }

    /// The `$data` rows for `chunks`, or the reason why one must not be stored.
    fn snippet_rows(
        &self,
        chunks: Vec<AstChunk>,
        embeddings: Vec<Vec<f32>>,
    ) -> Result<Vec<DataValue>> {
        if chunks.len() != embeddings.len() {
            return Err(miette!("Mismatch between chunks and embeddings length"));
        }

        // DoD-2: belt-and-braces — reject zero-length and all-zero embeddings
        // (never silently skip). Match only all-zero / empty, never a norm threshold.
        for (i, embedding) in embeddings.iter().enumerate() {
            if embedding.is_empty() {
                return Err(miette!(
                    "Refusing to store zero-length embedding at index {i} (snippet '{}')",
                    chunks
                        .get(i)
                        .map(|c| c.name.as_str())
                        .unwrap_or("<unknown>")
                ));
            }
            if is_all_zero(embedding) {
                return Err(miette!(
                    "Refusing to store all-zero embedding at index {i} (snippet '{}')",
                    chunks
                        .get(i)
                        .map(|c| c.name.as_str())
                        .unwrap_or("<unknown>")
                ));
            }
        }

        let mut data_rows = Vec::new();
        for (chunk, embedding) in chunks.into_iter().zip(embeddings) {
            if embedding.len() != self.dim {
                return Err(miette::miette!(
                    "Embedding dimension mismatch: expected {}, got {}",
                    self.dim,
                    embedding.len()
                ));
            }
            // After DoD-2 rejection above, normalize is expected to succeed for
            // finite non-zero vectors; NaN/Inf-only vectors still fail loudly.
            let normalized_embedding = normalize_vector(embedding).ok_or_else(|| {
                miette!(
                    "Refusing to store invalid embedding for snippet '{}' in '{}' (zero magnitude after sanitization)",
                    chunk.name,
                    chunk.file_path
                )
            })?;
            let row = vec![
                DataValue::from(chunk.file_path.replace('\\', "/")),
                DataValue::from(chunk.name),
                DataValue::from(chunk.offset as i64),
                DataValue::Vec(Box::new(cozo::Vector::F32(normalized_embedding.into()))),
            ];
            data_rows.push(DataValue::List(Box::new(row)));
        }

        Ok(data_rows)
    }

    /// Whether a write of `new_rows` snippets drops the vector index first and
    /// builds it once afterwards.
    pub(crate) fn rebuilds_index_for(&self, new_rows: usize) -> bool {
        HnswRefreshPlan::for_batch_with_threshold(
            new_rows,
            self.skip_hnsw,
            self.hnsw_rebuild_threshold,
        )
        .rebuild_after_put
    }

    /// Until [`Self::rebuild_hnsw_index`], queries compare with every vector.
    pub(crate) fn drop_hnsw_index(&self) {
        // Fails only when there is no index.
        let _ = self
            .storage
            .run_script("::hnsw drop snippet_embedding:snippet_idx");
    }

    /// Replace the snippets of `files` (key, content hash) by `chunks` and record
    /// the hashes. Returns `true` when a damaged vector index had to be dropped.
    ///
    /// One transaction, so that a run that stops at any moment leaves each file
    /// either as it was or complete with its hash.
    pub(crate) fn replace_files(
        &self,
        files: &[(String, String)],
        chunks: Vec<AstChunk>,
        embeddings: Vec<Vec<f32>>,
    ) -> Result<bool> {
        use std::collections::BTreeMap;

        let data_rows = self.snippet_rows(chunks, embeddings)?;
        let paths: Vec<DataValue> = files
            .iter()
            .map(|(key, _)| DataValue::from(vec![DataValue::from(key.as_str())]))
            .collect();
        let hashes: Vec<DataValue> = files
            .iter()
            .map(|(key, hash)| {
                DataValue::from(vec![
                    DataValue::from(key.as_str()),
                    DataValue::from(hash.as_str()),
                ])
            })
            .collect();

        let mut scripts = vec![(
            "paths[file_path] <- $paths\n\
             ?[file_path, name, line_offset] := paths[file_path], *snippet_embedding{file_path, name, line_offset}\n\
             :rm snippet_embedding {file_path, name, line_offset}",
            BTreeMap::from([("paths".to_string(), DataValue::from(paths))]),
        )];
        if !data_rows.is_empty() {
            scripts.push((
                "?[file_path, name, line_offset, embedding] <- $data :put snippet_embedding",
                BTreeMap::from([("data".to_string(), DataValue::from(data_rows))]),
            ));
        }
        scripts.push((
            "?[file_path, content_hash] <- $data :put semantic_file_hash",
            BTreeMap::from([("data".to_string(), DataValue::from(hashes))]),
        ));

        let mut attempts = 0;
        loop {
            match self.storage.run_atomically(scripts.clone()) {
                Ok(()) => return Ok(attempts > 0),
                Err(e) if attempts < 3 && is_damaged_index(&e) => {
                    attempts += 1;
                    warn!(
                        "HNSW storage issue detected ({e}). Attempting self-healing (attempt {attempts}/3)..."
                    );
                    self.drop_hnsw_index();
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub fn index_chunks(&self, chunks: Vec<AstChunk>, embeddings: Vec<Vec<f32>>) -> Result<()> {
        use cozo::ScriptMutability;
        use std::collections::BTreeMap;

        let batch_len = chunks.len();
        let data_rows = self.snippet_rows(chunks, embeddings)?;

        let refresh_plan = HnswRefreshPlan::for_batch_with_threshold(
            batch_len,
            self.skip_hnsw,
            self.hnsw_rebuild_threshold,
        );
        let mut rebuild_after_put = refresh_plan.rebuild_after_put;
        if refresh_plan.drop_before_put {
            debug!(
                "Large semantic batch detected ({batch_len} chunks). Temporarily dropping HNSW index for stable ingestion."
            );
            let _ = self
                .storage
                .run_script("::hnsw drop snippet_embedding:snippet_idx");
        }

        if data_rows.is_empty() {
            return Ok(());
        }

        let mut params = BTreeMap::new();
        params.insert("data".to_string(), DataValue::from(data_rows));

        let script = "?[file_path, name, line_offset, embedding] <- $data :put snippet_embedding";

        // Only a damaged index is retried; the store waits for a lock itself.
        let mut attempts = 0;
        let max_attempts = 3;
        loop {
            match self.storage.run_script_with_params(
                script,
                params.clone(),
                ScriptMutability::Mutable,
            ) {
                Ok(_) => break,
                Err(e) if attempts < max_attempts && is_damaged_index(&e) => {
                    attempts += 1;
                    warn!(
                        "HNSW storage issue detected ({}). Attempting self-healing (attempt {}/{})...",
                        e, attempts, max_attempts
                    );
                    let _ = self
                        .storage
                        .run_script("::hnsw drop snippet_embedding:snippet_idx");
                    rebuild_after_put = !self.skip_hnsw;
                }
                Err(e) => return Err(e),
            }
        }

        // Rebuild/refresh index after batch put
        if rebuild_after_put {
            self.rebuild_hnsw_index()?;
        }

        Ok(())
    }

    pub fn rebuild_hnsw_index(&self) -> Result<()> {
        debug!("Building HNSW index for snippet_embedding...");

        // 1. Ensure any stale index is gone
        let _ = self
            .storage
            .run_script("::hnsw drop snippet_embedding:snippet_idx");

        // 2. Create the index
        let hnsw_script = format!(
            "::hnsw create snippet_embedding:snippet_idx {{dim:{},dtype:F32,fields:[embedding],distance:L2,m:16,ef_construction:100}}",
            self.dim
        );

        // The store waits for a lock itself.
        self.storage.run_script(&hnsw_script)?;
        self.mark_index_build();

        debug!("HNSW index built successfully");
        Ok(())
    }

    /// Unscoped semantic query (tests / internal). Production surfaces must use
    /// [`Self::query_scoped`] so foreign work-root keys never surface.
    pub fn query(&self, query_vector: Vec<f32>, k: usize) -> Result<Vec<SemanticHit>> {
        let candidate_k = default_candidate_k(k);
        let candidates = self.query_candidates(query_vector, candidate_k)?;
        Ok(truncate_hits(candidates, k))
    }

    /// Work-root-scoped semantic query (production SoT).
    ///
    /// Pipeline (0152):
    /// 1. Overfetch candidates (HNSW / cos_dist / Tier-3) with zero-vector exclusion (0096)
    /// 2. Filter to paths under `work_root` (drop foreign absolute leftovers)
    /// 3. Emit relative keys for absolute-under-root legacy hits
    /// 4. Truncate to `k`
    /// 5. If kept &lt; k and foreign drops &gt; 0: **one-shot** re-query with larger candidate cap
    ///
    /// Re-query formula: `retry_candidate_k = min(max(first_candidate_k * 2, 100), 200)`
    /// when `first_candidate_k < 200`; otherwise `min(first_candidate_k * 2, 500)`.
    ///
    /// Returns `(hits, filtered_foreign_count)`.
    pub fn query_scoped(
        &self,
        work_root: &std::path::Path,
        query_vector: Vec<f32>,
        k: usize,
    ) -> Result<ScopedQueryResult> {
        let first_candidate_k = default_candidate_k(k);
        let (mut hits, mut foreign) =
            self.query_scoped_once(work_root, query_vector.clone(), k, first_candidate_k)?;

        if hits.len() < k && foreign > 0 {
            let retry_k = retry_candidate_k(first_candidate_k);
            if retry_k > first_candidate_k {
                debug!(
                    "query_scoped under-filled (kept={}, k={}, foreign={}); re-query candidate_k {} → {}",
                    hits.len(),
                    k,
                    foreign,
                    first_candidate_k,
                    retry_k
                );
                let (retry_hits, retry_foreign) =
                    self.query_scoped_once(work_root, query_vector, k, retry_k)?;
                hits = retry_hits;
                // Report total foreign seen on the larger pass (honesty residual).
                foreign = retry_foreign;
            }
        }

        Ok((hits, foreign))
    }

    fn query_scoped_once(
        &self,
        work_root: &std::path::Path,
        query_vector: Vec<f32>,
        k: usize,
        candidate_k: usize,
    ) -> Result<ScopedQueryResult> {
        #[cfg(test)]
        QUERY_SCOPED_ONCE_FETCHES.with(|c| {
            let n = c.get();
            c.set(n.saturating_add(1));
        });

        use crate::util::path::{display_path_under_work_root, path_is_under_work_root};

        let candidates = self.query_candidates(query_vector, candidate_k)?;
        let mut kept = Vec::new();
        let mut foreign: u64 = 0;
        for (file_path, name, offset, dist) in candidates {
            if path_is_under_work_root(work_root, &file_path) {
                let display =
                    display_path_under_work_root(work_root, &file_path).unwrap_or(file_path);
                kept.push((display, name, offset, dist));
            } else {
                foreign = foreign.saturating_add(1);
            }
        }
        Ok((truncate_hits(kept, k), foreign))
    }

    /// Fetch up to `candidate_k` ranked hits (zero-vector excluded). Does **not**
    /// apply work-root filtering — use [`Self::query_scoped`] for production.
    fn query_candidates(
        &self,
        query_vector: Vec<f32>,
        candidate_k: usize,
    ) -> Result<Vec<SemanticHit>> {
        use cozo::ScriptMutability;
        use std::collections::BTreeMap;

        let query_vector = match normalize_vector(query_vector) {
            Some(v) => v,
            None => {
                tracing::warn!("Query vector is invalid (zero magnitude). Aborting search.");
                return Ok(Vec::new());
            }
        };

        let mut params = BTreeMap::new();
        params.insert(
            "query_vec".to_string(),
            DataValue::Vec(Box::new(cozo::Vector::F32(query_vector.clone().into()))),
        );

        // Tier 1: HNSW candidate generation with exact Cozo-side cosine reranking.
        // Over-fetch candidates so zero-magnitude legacy rows excluded at parse
        // time (DoD-7b) do not starve the top-k.
        let hnsw_script = format!(
            "?[file_path, name, line_offset, dist] := ~snippet_embedding:snippet_idx{{file_path, name, line_offset | query: $query_vec, k: {candidate_k}, ef: 100}}, *snippet_embedding{{file_path, name, line_offset, embedding}}, dist = cos_dist(embedding, $query_vec) :order +dist :limit {candidate_k}"
        );
        let res = self.storage.run_script_with_params(
            &hnsw_script,
            params.clone(),
            ScriptMutability::Immutable,
        );

        match res {
            Ok(r) => {
                debug!("Semantic query served by HNSW index");
                return parse_hnsw_results(r, candidate_k);
            }
            Err(e)
                if e.to_string().contains("hnsw_index_not_found")
                    || e.to_string().contains("no_implementation") =>
            {
                warn!("HNSW index unavailable, falling back to Cozo-native cos_dist.");
                // Fall through to Tier 2
            }
            Err(e) => return Err(e),
        }

        // Tier 2: CozoDB-native cos_dist query (over-fetch for DoD-7b filter)
        let cos_dist_script = format!(
            "?[file_path, name, line_offset, dist] := *snippet_embedding{{file_path, name, line_offset, embedding}}, dist = cos_dist(embedding, $query_vec) :order +dist :limit {}",
            candidate_k
        );
        let cos_res = self.storage.run_script_with_params(
            &cos_dist_script,
            params.clone(),
            ScriptMutability::Immutable,
        );

        match cos_res {
            Ok(r) => {
                debug!("Semantic query served by Cozo-native cos_dist");
                return parse_hnsw_results(r, candidate_k);
            }
            Err(e) if e.to_string().contains("no_implementation") => {
                warn!("Cozo-native cos_dist unavailable, falling back to Rust-side cosine_sim.");
                // Fall through to Tier 3
            }
            Err(e) => return Err(e),
        }

        // Tier 3: Rust-side cosine_sim loop (last-resort safety net)
        warn!(
            "Serving semantic query via Rust-side cosine_sim (slow path) — consider running 'ledgerful update --migrate' and 'ledgerful index --semantic'."
        );
        let all_script = "?[file_path,name,line_offset,embedding] := *snippet_embedding{file_path,name,line_offset,embedding}";
        let all_res = self.storage.run_script(all_script)?;

        let mut scored_results = Vec::new();
        for row in all_res.rows {
            if let (
                Some(DataValue::Str(file_path)),
                Some(DataValue::Str(name)),
                Some(DataValue::Num(Num::Int(offset))),
                Some(DataValue::Vec(v)),
            ) = (row.first(), row.get(1), row.get(2), row.get(3))
            {
                let candidate_vec: Vec<f32> = match &**v {
                    cozo::Vector::F32(vec) => vec.to_vec(),
                    cozo::Vector::F64(vec) => vec.iter().map(|&x| x as f32).collect(),
                };

                // DoD-7b: exclude zero-magnitude stored vectors at query time
                if candidate_vec.is_empty() || is_all_zero(&candidate_vec) {
                    continue;
                }
                if normalize_vector(candidate_vec.clone()).is_none() {
                    continue;
                }

                if let Ok(sim) = cosine_sim(&query_vector, &candidate_vec) {
                    if !sim.is_finite() {
                        continue;
                    }
                    scored_results.push((
                        file_path.to_string(),
                        name.to_string(),
                        *offset as usize,
                        sim,
                    ));
                }
            }
        }

        scored_results.sort_by(|a, b| {
            b.3.partial_cmp(&a.3)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        // Return cos_dist values (1.0 - sim) for consistency with the HNSW/cos_dist paths
        Ok(truncate_hits(
            scored_results
                .into_iter()
                .map(|(f, n, o, s)| (f, n, o, 1.0 - s))
                .collect(),
            candidate_k,
        ))
    }
}

/// First-pass overfetch multiplier (0096): `candidate_k = max(k * 10, 50)`.
const DEFAULT_CANDIDATE_MULTIPLIER: usize = 10;
/// Floor for first-pass overfetch (0096 zero-vector headroom).
const MIN_DEFAULT_CANDIDATE_K: usize = 50;
/// Retry low-arm threshold: `first_candidate_k < 200` uses the 100–200 clamp.
const RETRY_CANDIDATE_LOW_THRESHOLD: usize = 200;
/// Low-arm retry floor.
const RETRY_CANDIDATE_LOW_MIN: usize = 100;
/// Low-arm retry cap (same numeric as the low-arm threshold).
const RETRY_CANDIDATE_LOW_MAX: usize = 200;
/// High-arm retry cap (`k >= 50` already skips: retry_k == first at 500).
const RETRY_CANDIDATE_HIGH_MAX: usize = 500;

/// First-pass overfetch: `max(k * 10, 50)` (0096 zero-vector headroom).
fn default_candidate_k(k: usize) -> usize {
    k.saturating_mul(DEFAULT_CANDIDATE_MULTIPLIER)
        .max(MIN_DEFAULT_CANDIDATE_K)
}

/// One-shot re-query cap when work-root filter under-fills top-k (0152).
///
/// Low arm (`first < 200`): `min(max(first * 2, 100), 200)`.
/// High arm (`first >= 200`): `min(first * 2, 500)`.
fn retry_candidate_k(first_candidate_k: usize) -> usize {
    if first_candidate_k < RETRY_CANDIDATE_LOW_THRESHOLD {
        first_candidate_k
            .saturating_mul(2)
            .clamp(RETRY_CANDIDATE_LOW_MIN, RETRY_CANDIDATE_LOW_MAX)
    } else {
        first_candidate_k
            .saturating_mul(2)
            .min(RETRY_CANDIDATE_HIGH_MAX)
    }
}

#[cfg(test)]
thread_local! {
    /// Per-thread fetch count for [`VectorStore::query_scoped_once`].
    /// Thread-local so parallel nextest threads cannot race the skip/retry canaries.
    static QUERY_SCOPED_ONCE_FETCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Test-only: how many times [`VectorStore::query_scoped_once`] ran on this thread.
#[cfg(test)]
fn query_scoped_once_fetch_count() -> usize {
    QUERY_SCOPED_ONCE_FETCHES.with(|c| c.get())
}

/// Test-only: reset this thread's `query_scoped_once` fetch counter.
#[cfg(test)]
fn reset_query_scoped_once_fetch_count() {
    QUERY_SCOPED_ONCE_FETCHES.with(|c| c.set(0));
}

fn truncate_hits(mut hits: Vec<SemanticHit>, k: usize) -> Vec<SemanticHit> {
    if hits.len() > k {
        hits.truncate(k);
    }
    hits
}

/// The write errors that a drop of the vector index can cure.
fn is_damaged_index(error: &miette::Report) -> bool {
    let message = error.to_string();
    message.contains("Invalid neighbor degree") || message.contains("corruption")
}

/// True when every element is exactly `0.0` (all-zero / zero-length check
/// for DoD-2 / DoD-7). Does **not** use a norm threshold (spec §6).
fn is_all_zero(vector: &[f32]) -> bool {
    !vector.is_empty() && vector.iter().all(|&x| x == 0.0)
}

/// Normalize a vector to unit length.
///
/// Sanitizes any `NaN` or `Inf` values to `0.0` before computing the norm.
/// If the resulting magnitude is zero or near-zero (< 1e-9), returns `None`
/// to indicate the embedding is invalid and should not be stored or queried.
fn normalize_vector(mut vector: Vec<f32>) -> Option<Vec<f32>> {
    // 1. Sanitize: replace NaN/Inf with 0.0
    for value in &mut vector {
        if !value.is_finite() {
            *value = 0.0;
        }
    }

    // 2. Compute magnitude and normalise
    let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 1e-9 {
        for value in &mut vector {
            *value /= norm;
        }
        Some(vector)
    } else {
        None
    }
}

/// Parse Cozo HNSW / cos_dist rows. **Excludes** non-finite distances
/// (DoD-7b: zero-magnitude stored vectors yield NaN from `cos_dist` and
/// must not rank). Truncates to `limit` after filtering.
fn parse_hnsw_results(res: cozo::NamedRows, limit: usize) -> Result<Vec<SemanticHit>> {
    let mut results = Vec::new();
    for row in res.rows {
        if let (
            Some(DataValue::Str(file_path)),
            Some(DataValue::Str(name)),
            Some(DataValue::Num(Num::Int(offset))),
            Some(DataValue::Num(Num::Float(dist))),
        ) = (row.first(), row.get(1), row.get(2), row.get(3))
        {
            let dist_f32 = *dist as f32;
            // DoD-7b: drop NaN/Inf rather than clamping into the ranking.
            if !dist_f32.is_finite() {
                tracing::debug!(
                    "Excluding non-finite cos_dist for {}::{} (legacy zero-magnitude row?)",
                    file_path,
                    name
                );
                continue;
            }
            results.push((
                file_path.to_string(),
                name.to_string(),
                *offset as usize,
                dist_f32,
            ));
        }
    }
    if results.len() > limit {
        results.truncate(limit);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_regular_vector_has_unit_magnitude() {
        let v = normalize_vector(vec![3.0_f32, 4.0_f32]).unwrap();
        let mag: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!(
            (mag - 1.0).abs() < 1e-5,
            "magnitude should be 1.0, got {mag}"
        );
        assert!(v.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn normalize_zero_vector_returns_none() {
        let v = normalize_vector(vec![0.0_f32, 0.0_f32, 0.0_f32]);
        assert!(v.is_none());
    }

    #[test]
    fn normalize_nan_inputs_are_sanitized_to_valid_or_none() {
        let v = normalize_vector(vec![f32::NAN, 1.0_f32, 0.0_f32]).unwrap();
        assert!(
            v.iter().all(|x| x.is_finite()),
            "all elements must be finite"
        );
        assert_eq!(v[0], 0.0);
        assert!((v[1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn normalize_inf_inputs_are_sanitized_to_none() {
        let v = normalize_vector(vec![f32::INFINITY, 0.0_f32]);
        assert!(v.is_none());
    }

    #[test]
    fn normalize_empty_vector_does_not_panic() {
        let v = normalize_vector(vec![]);
        assert!(v.is_none());
    }

    #[test]
    fn hnsw_refresh_plan_keeps_existing_index_for_small_batches() {
        let plan = HnswRefreshPlan::for_batch(25, false);
        assert!(!plan.drop_before_put);
        assert!(!plan.rebuild_after_put);
    }

    #[test]
    fn hnsw_refresh_plan_rebuilds_for_large_batches() {
        let plan = HnswRefreshPlan::for_batch(500, false);
        assert!(plan.drop_before_put);
        assert!(plan.rebuild_after_put);
    }

    #[test]
    fn hnsw_refresh_plan_skips_when_disabled() {
        let plan = HnswRefreshPlan::for_batch(1000, true);
        assert!(!plan.drop_before_put);
        assert!(!plan.rebuild_after_put);
    }

    #[test]
    fn hnsw_refresh_plan_respects_configured_threshold() {
        let below = HnswRefreshPlan::for_batch_with_threshold(49, false, 50);
        assert!(!below.drop_before_put);
        assert!(!below.rebuild_after_put);

        let at_threshold = HnswRefreshPlan::for_batch_with_threshold(50, false, 50);
        assert!(at_threshold.drop_before_put);
        assert!(at_threshold.rebuild_after_put);
    }

    fn test_chunk(name: &str) -> AstChunk {
        AstChunk {
            file_path: "t.rs".to_string(),
            name: name.to_string(),
            qualified_name: None,
            kind: crate::index::symbols::SymbolKind::Function,
            content: format!("fn {name}() {{}}"),
            docstring: None,
            range: (0, 10),
            lines: (1, 1),
            offset: 0,
        }
    }

    /// 0741: the store waits five seconds for a lock; writing vectors must not
    /// repeat that wait.
    #[test]
    fn index_chunks_in_a_locked_store_fails_after_one_wait() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ledger.cozo");
        let storage = CozoStorage::new(&path).expect("create the store");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        let write = || store.index_chunks(vec![test_chunk("a_fn")], vec![vec![1.0_f32, 0.0, 0.0]]);
        let writer = rusqlite::Connection::open(&path).expect("second connection");
        writer.execute_batch("BEGIN IMMEDIATE").expect("write lock");
        let start = std::time::Instant::now();
        let error = format!("{:?}", write().expect_err("the store is locked"));
        // Four stacked waits would take 20 seconds.
        assert!(
            start.elapsed() < std::time::Duration::from_secs(15),
            "{:?}",
            start.elapsed()
        );
        assert!(error.contains("locked"), "{error}");
        drop(writer);
        write().expect("write after the lock is gone");
        assert_eq!(store.get_vector_count().expect("count"), 1);
    }

    /// 0743: a store of an older release gets its vector index built again,
    /// once, and loses the text index that no query reads.
    #[test]
    fn an_older_store_gets_its_vector_index_built_again_once() {
        let storage = CozoStorage::new_in_memory().expect("store");
        let run = |script: &str| storage.run_script(script).expect(script);
        // An index of another shape shows whether it was built again.
        let plant = || {
            run("::hnsw drop snippet_embedding:snippet_idx");
            run(
                "::hnsw create snippet_embedding:snippet_idx {dim:3,dtype:F32,fields:[embedding],distance:L2,m:7,ef_construction:100}",
            );
            format!("{:?}", run("::indices snippet_embedding").rows)
        };
        let indices = || format!("{:?}", run("::indices snippet_embedding").rows);

        let store = VectorStore::new(&storage, 3, false).expect("new store");
        let fresh = indices();
        assert!(!fresh.contains("fts_idx"), "{fresh}");
        store
            .index_chunks(vec![test_chunk("a_fn")], vec![vec![1.0_f32, 0.0, 0.0]])
            .expect("write");

        // A store that carries the mark keeps its index.
        let planted = plant();
        assert_ne!(planted, fresh);
        store.refresh_older_indexes().expect("marked store");
        assert_eq!(indices(), planted);

        run("?[key] <- [['snippet_index_build']] :rm cozo_meta {key}");
        run("::fts create snippet_embedding:fts_idx {extractor: name, tokenizer: Simple}");
        assert_ne!(indices(), planted);
        // With the vector index switched off, only the text index goes.
        VectorStore::new(&storage, 3, true)
            .and_then(|store| store.refresh_older_indexes())
            .expect("without the vector index");
        assert_eq!(indices(), planted);

        // Opening the store, as `ask` does, changes nothing.
        let store = VectorStore::new(&storage, 3, false).expect("open an older store");
        assert_eq!(indices(), planted);
        store.refresh_older_indexes().expect("older store");
        assert_eq!(indices(), fresh);
        let hits = store.query(vec![1.0, 0.0, 0.0], 1).expect("query");
        assert_eq!(hits.len(), 1);

        let planted = plant();
        store.refresh_older_indexes().expect("second time");
        assert_eq!(indices(), planted);
    }

    /// 0758: a write that fails half way leaves the old snippets and no hash.
    #[test]
    fn replace_files_takes_effect_as_a_whole_or_not_at_all() {
        let storage = CozoStorage::new_in_memory().expect("store");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        store
            .index_chunks(vec![test_chunk("old_fn")], vec![vec![1.0_f32, 0.0, 0.0]])
            .expect("write");
        let files = [("t.rs".to_string(), "hash".to_string())];
        let replace = || {
            store.replace_files(
                &files,
                vec![test_chunk("new_fn")],
                vec![vec![0.0_f32, 1.0, 0.0]],
            )
        };
        let names = || {
            let rows = storage
                .run_script("?[name] := *snippet_embedding{name}")
                .expect("names")
                .rows;
            format!("{rows:?}")
        };

        // Without the hash relation the last statement fails.
        replace().expect_err("no hash relation");
        assert!(names().contains("old_fn"), "{}", names());
        assert!(!names().contains("new_fn"), "{}", names());

        storage
            .run_script(":create semantic_file_hash {file_path => content_hash: String}")
            .expect("hash relation");
        assert!(!replace().expect("replace"));
        assert!(names().contains("new_fn"), "{}", names());
        assert!(!names().contains("old_fn"), "{}", names());
        let hashes = storage
            .run_script("?[file_path] := *semantic_file_hash{file_path}")
            .expect("hashes");
        assert_eq!(hashes.rows.len(), 1);
    }

    /// DoD-2: index_chunks rejects all-zero embeddings independently of the embedder.
    #[test]
    fn index_chunks_rejects_all_zero_embeddings() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        let chunks = vec![test_chunk("zero_fn")];
        let embeddings = vec![vec![0.0_f32, 0.0, 0.0]];
        let err = store
            .index_chunks(chunks, embeddings)
            .expect_err("all-zero must be rejected");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("all-zero") || msg.contains("zero"),
            "expected all-zero rejection, got: {msg}"
        );
        assert_eq!(store.get_vector_count().unwrap_or(0), 0);
    }

    /// DoD-2: index_chunks rejects zero-length embeddings.
    #[test]
    fn index_chunks_rejects_zero_length_embeddings() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        let chunks = vec![test_chunk("empty_fn")];
        let embeddings = vec![vec![]];
        let err = store
            .index_chunks(chunks, embeddings)
            .expect_err("zero-length must be rejected");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("zero-length") || msg.contains("zero"),
            "expected zero-length rejection, got: {msg}"
        );
        assert_eq!(store.get_vector_count().unwrap_or(0), 0);
    }

    /// DoD-2 / sparse: legitimately sparse (not all-zero) vectors are accepted.
    #[test]
    fn index_chunks_accepts_sparse_non_zero_embeddings() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        let chunks = vec![test_chunk("sparse_fn")];
        // Sparse but not all-zero — must not be rejected by the all-zero gate.
        let embeddings = vec![vec![0.0_f32, 0.0, 1.0]];
        store
            .index_chunks(chunks, embeddings)
            .expect("sparse non-zero must be accepted");
        assert_eq!(store.get_vector_count().unwrap_or(0), 1);
    }

    /// DoD-7: count_zero_vectors reports without deleting.
    #[test]
    fn count_zero_vectors_does_not_delete() {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        // Insert one valid vector via the guarded API.
        store
            .index_chunks(vec![test_chunk("good")], vec![vec![1.0, 0.0, 0.0]])
            .expect("valid insert");
        // Bypass the guard to plant a legacy zero row (simulates pre-0096 junk).
        let mut params = BTreeMap::new();
        params.insert(
            "data".to_string(),
            DataValue::from(vec![DataValue::List(Box::new(vec![
                DataValue::from("t.rs"),
                DataValue::from("junk"),
                DataValue::from(1_i64),
                DataValue::Vec(Box::new(cozo::Vector::F32(vec![0.0_f32, 0.0, 0.0].into()))),
            ]))]),
        );
        storage
            .run_script_with_params(
                "?[file_path, name, line_offset, embedding] <- $data :put snippet_embedding",
                params,
                ScriptMutability::Mutable,
            )
            .expect("plant junk");

        let before_total = store.get_vector_count().expect("count");
        let zeros = store.count_zero_vectors().expect("zero count");
        assert_eq!(zeros, 1, "exactly one planted zero row");
        let after_total = store.get_vector_count().expect("count after");
        assert_eq!(
            before_total, after_total,
            "count_zero_vectors must not delete rows"
        );
        assert_eq!(after_total, 2);
    }

    /// DoD-7b: query with a valid vector excludes all-zero stored rows from ranking.
    #[test]
    fn query_excludes_zero_magnitude_stored_vectors() {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        store
            .index_chunks(
                vec![test_chunk("good_a"), test_chunk("good_b")],
                vec![vec![1.0, 0.0, 0.0], vec![0.0, 1.0, 0.0]],
            )
            .expect("valid inserts");
        // Plant all-zero junk.
        let mut params = BTreeMap::new();
        params.insert(
            "data".to_string(),
            DataValue::from(vec![DataValue::List(Box::new(vec![
                DataValue::from("t.rs"),
                DataValue::from("junk_zero"),
                DataValue::from(99_i64),
                DataValue::Vec(Box::new(cozo::Vector::F32(vec![0.0_f32, 0.0, 0.0].into()))),
            ]))]),
        );
        storage
            .run_script_with_params(
                "?[file_path, name, line_offset, embedding] <- $data :put snippet_embedding",
                params,
                ScriptMutability::Mutable,
            )
            .expect("plant junk");

        let results = store
            .query(vec![1.0, 0.0, 0.0], 10)
            .expect("query must succeed");
        assert!(
            results.iter().all(|(_, name, _, _)| name != "junk_zero"),
            "zero-magnitude stored vector must not appear in results: {results:?}"
        );
        assert!(
            !results.is_empty(),
            "valid rows must still be returned under a valid query vector"
        );
        assert_eq!(results[0].1, "good_a");
    }

    fn plant_embedding(
        storage: &CozoStorage,
        file_path: &str,
        name: &str,
        offset: i64,
        embedding: Vec<f32>,
    ) {
        use cozo::{DataValue, ScriptMutability};
        use std::collections::BTreeMap;

        // Normalize like production puts so cos_dist is well-defined.
        let emb = normalize_vector(embedding).expect("test embedding must normalize");
        let mut params = BTreeMap::new();
        params.insert(
            "data".to_string(),
            DataValue::from(vec![DataValue::List(Box::new(vec![
                DataValue::from(file_path),
                DataValue::from(name),
                DataValue::from(offset),
                DataValue::Vec(Box::new(cozo::Vector::F32(emb.into()))),
            ]))]),
        );
        storage
            .run_script_with_params(
                "?[file_path, name, line_offset, embedding] <- $data :put snippet_embedding",
                params,
                ScriptMutability::Mutable,
            )
            .expect("plant embedding");
    }

    /// 0152: filter-before-truncate — foreign top-k must not empty local hits.
    #[test]
    fn query_scoped_filter_before_truncate_keeps_local_hits() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        let dir_local = tempfile::tempdir().expect("local root");
        let dir_foreign = tempfile::tempdir().expect("foreign root");
        let work_root = dir_local.path();

        // Plant many foreign absolute keys that rank first (identical to query).
        for i in 0..15 {
            let fp = dir_foreign
                .path()
                .join(format!("foreign_{i}.rs"))
                .to_string_lossy()
                .replace('\\', "/");
            plant_embedding(
                &storage,
                &fp,
                &format!("foreign_{i}"),
                i as i64,
                vec![1.0, 0.0, 0.0],
            );
        }
        // Local under-root hit ranks slightly lower (orthogonal component).
        plant_embedding(&storage, "src/local.rs", "local_fn", 0, vec![0.9, 0.1, 0.0]);

        let (hits, foreign) = store
            .query_scoped(work_root, vec![1.0, 0.0, 0.0], 5)
            .expect("query_scoped");
        assert!(
            foreign > 0,
            "expected foreign rows filtered from overfetch: foreign={foreign}"
        );
        assert!(
            !hits.is_empty(),
            "local under-root hit must survive filter-before-truncate: {hits:?}"
        );
        let foreign_marker = dir_foreign.path().to_string_lossy().replace('\\', "/");
        assert!(
            hits.iter()
                .all(|(p, _, _, _)| !p.replace('\\', "/").contains(&foreign_marker)),
            "no foreign absolute paths in results: {hits:?}"
        );
        assert!(
            hits.iter()
                .any(|(p, n, _, _)| p == "src/local.rs" || n == "local_fn"),
            "local hit missing: {hits:?}"
        );
    }

    /// 0152 DoD-1: shared state with absolute poison under B never surfaces when querying from A.
    #[test]
    fn query_scoped_hermetic_multi_root_absolute_poison() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");

        let dir_a = tempfile::tempdir().expect("tempdir A");
        let dir_b = tempfile::tempdir().expect("tempdir B");
        let root_a = dir_a.path();
        let root_b = dir_b.path();

        // Relative key under A (normal write path).
        plant_embedding(&storage, "src/a.rs", "fn_a", 0, vec![1.0, 0.0, 0.0]);
        // Absolute poison for B (dogfood class: multi-root shared state_dir).
        let poison_b = root_b
            .join("src")
            .join("poison.rs")
            .to_string_lossy()
            .replace('\\', "/");
        plant_embedding(&storage, &poison_b, "fn_poison", 0, vec![1.0, 0.0, 0.0]);
        // Also plant absolute-under-A legacy key (should rewrite to relative, keep).
        let legacy_a = root_a
            .join("src")
            .join("legacy.rs")
            .to_string_lossy()
            .replace('\\', "/");
        plant_embedding(&storage, &legacy_a, "fn_legacy", 0, vec![0.0, 1.0, 0.0]);

        let (hits, foreign) = store
            .query_scoped(root_a, vec![1.0, 0.0, 0.0], 10)
            .expect("query_scoped from A");
        let b_marker = root_b.to_string_lossy().replace('\\', "/");
        assert!(
            hits.iter().all(|(p, _, _, _)| {
                !p.contains("poison") && !p.replace('\\', "/").contains(&b_marker)
            }),
            "query from A must never return B poison paths: {hits:?}"
        );
        assert!(
            foreign >= 1,
            "absolute B poison should count as filtered foreign: foreign={foreign}"
        );
        assert!(
            hits.iter()
                .any(|(p, n, _, _)| p == "src/a.rs" || n == "fn_a"),
            "A relative hit missing: {hits:?}"
        );

        // Legacy absolute under A should surface as relative key.
        let (all_a, _) = store
            .query_scoped(root_a, vec![0.5, 0.5, 0.0], 20)
            .expect("broad query");
        let legacy = all_a.iter().find(|(_, n, _, _)| n == "fn_legacy");
        if let Some((p, _, _, _)) = legacy {
            assert_eq!(
                p, "src/legacy.rs",
                "absolute-under-root legacy must emit relative key, got {p}"
            );
        }
        for (p, _, _, _) in &all_a {
            assert!(
                path_looks_relative(p),
                "results should emit relative keys, got {p}"
            );
        }
    }

    fn path_looks_relative(p: &str) -> bool {
        !(p.starts_with('/') || (p.len() >= 2 && p.as_bytes()[1] == b':'))
    }

    #[test]
    fn default_candidate_k_formula() {
        assert_eq!(default_candidate_k(1), 50);
        assert_eq!(default_candidate_k(10), 100);
    }

    #[test]
    fn retry_candidate_k_formula() {
        assert_eq!(retry_candidate_k(50), 100);
        assert_eq!(retry_candidate_k(100), 200);
        assert_eq!(retry_candidate_k(150), 200);
        assert_eq!(retry_candidate_k(200), 400);
        assert_eq!(retry_candidate_k(300), 500);
        assert_eq!(retry_candidate_k(500), 500);
        assert_eq!(retry_candidate_k(600), 500);
    }

    /// 0255: all-local corpus + underfill does **not** retry (`foreign == 0`).
    #[test]
    fn query_scoped_foreign_zero_skips_retry() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        let dir_local = tempfile::tempdir().expect("local root");
        let work_root = dir_local.path();

        plant_embedding(&storage, "src/a.rs", "local_a", 0, vec![1.0, 0.0, 0.0]);
        plant_embedding(&storage, "src/b.rs", "local_b", 1, vec![0.9, 0.1, 0.0]);

        reset_query_scoped_once_fetch_count();
        let (hits, foreign) = store
            .query_scoped(work_root, vec![1.0, 0.0, 0.0], 5)
            .expect("query_scoped");
        assert_eq!(
            foreign, 0,
            "all-local corpus must not count foreign: foreign={foreign}"
        );
        assert!(
            hits.len() < 5,
            "k larger than local corpus so underfill holds: hits={hits:?}"
        );
        assert_eq!(
            query_scoped_once_fetch_count(),
            1,
            "foreign==0 must skip the one-shot re-query"
        );
    }

    /// 0255 canary: foreign underfill still takes the second fetch (counter works).
    #[test]
    fn query_scoped_foreign_underfill_retries() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        let dir_local = tempfile::tempdir().expect("local root");
        let dir_foreign = tempfile::tempdir().expect("foreign root");
        let work_root = dir_local.path();

        for i in 0..15 {
            let fp = dir_foreign
                .path()
                .join(format!("foreign_{i}.rs"))
                .to_string_lossy()
                .replace('\\', "/");
            plant_embedding(
                &storage,
                &fp,
                &format!("foreign_{i}"),
                i as i64,
                vec![1.0, 0.0, 0.0],
            );
        }
        plant_embedding(&storage, "src/local.rs", "local_fn", 0, vec![0.9, 0.1, 0.0]);

        reset_query_scoped_once_fetch_count();
        let (hits, foreign) = store
            .query_scoped(work_root, vec![1.0, 0.0, 0.0], 5)
            .expect("query_scoped");
        assert!(
            foreign > 0,
            "expected foreign rows filtered from overfetch: foreign={foreign}"
        );
        assert!(
            hits.len() < 5,
            "underfill must hold so retry is eligible: hits={hits:?}"
        );
        assert_eq!(
            query_scoped_once_fetch_count(),
            2,
            "foreign>0 underfill must run the one-shot re-query"
        );
    }

    /// 0161 Codex R1 / B7: missing `snippet_embedding` relation → Ok(0), not Err/panic.
    /// Production `get_vector_count().unwrap_or(0)` then resolves cold-store.
    #[test]
    fn get_vector_count_missing_relation_returns_zero() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");
        assert_eq!(store.get_vector_count().expect("initial count"), 0);

        // Cozo uses `::remove <rel>` (double-colon) to drop a stored relation.
        storage
            .run_script("::remove snippet_embedding")
            .expect("remove relation");
        let count = store
            .get_vector_count()
            .expect("missing relation must be Ok(0), not Err");
        assert_eq!(count, 0, "missing snippet_embedding must report 0 vectors");
        // Production soft-fail: unwrap_or(0) is a no-op on Ok(0).
        assert_eq!(store.get_vector_count().unwrap_or(0), 0);
    }

    /// Codex R1 P2: Cozo string escape for `'` must be doubled (`''`), not `\'`.
    /// Path keys with apostrophes must still purge from `snippet_embedding`.
    #[test]
    fn remove_file_snippets_handles_apostrophe_in_path_key() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("store");

        let key = "src/o'brien.rs";
        plant_embedding(&storage, key, "fn_ob", 0, vec![1.0, 0.0, 0.0]);
        plant_embedding(&storage, "src/other.rs", "fn_other", 0, vec![0.0, 1.0, 0.0]);
        assert_eq!(store.get_vector_count().expect("count"), 2);

        store
            .remove_file_snippets(key)
            .expect("remove apostrophe path key");
        assert_eq!(
            store.get_vector_count().expect("count after"),
            1,
            "apostrophe path must fully remove snippet rows"
        );
        let results = store.query(vec![0.0, 1.0, 0.0], 5).expect("query");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "src/other.rs");
    }

    #[test]
    fn new_without_hnsw_rejects_zero_dimension() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let err = match VectorStore::new_without_hnsw(&storage, 0) {
            Err(e) => e,
            Ok(_) => panic!("dim 0 must be refused"),
        };
        let msg = format!("{err:#}");
        assert!(
            msg.contains("dimension 0"),
            "expected dimension 0 refusal, got: {msg}"
        );
    }

    #[test]
    fn setup_recreates_zero_dimension_snippet_embedding() {
        let storage = CozoStorage::new_in_memory().expect("in-memory cozo");
        let created = storage.run_script(
            ":create snippet_embedding {file_path,name,line_offset=>embedding:<F32; 0>}",
        );
        if created.is_err() {
            // Some Cozo builds refuse dim-0 columns; leftover 0-dim is still a
            // production recovery path when the relation already exists.
            return;
        }
        let store = VectorStore::new_without_hnsw(&storage, 3).expect("recreate at dim 3");
        storage
            .verify_embedding_dimension("snippet_embedding", 3)
            .expect("schema must be 3-dim after recovery");
        assert_eq!(store.get_vector_count().unwrap_or(0), 0);
    }
}
