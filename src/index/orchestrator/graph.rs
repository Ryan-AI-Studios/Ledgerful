use super::ProjectIndexer;
use crate::state::layout::Layout;
use miette::Result;
use std::path::PathBuf;
use tracing::{info, warn};

/// Whether `run_graph_analysis` should re-run SQLite extract stages.
///
/// `Run` (default) is fail-safe for standalone callers such as
/// `scan --impact`. `AlreadyRan` skips `incremental_index` through
/// `infer_services` when `execute_main_mode` already extracted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SqliteExtractPolicy {
    AlreadyRan,
    #[default]
    Run,
}

/// Run the graph analysis pipeline used by `index --analyze-graph`.
///
/// This is decoupled from the CLI path so that `scan --impact` can trigger
/// graph analysis internally when observability config files change and the
/// graph is missing or stale. When `policy` is [`SqliteExtractPolicy::Run`],
/// it incrementally extracts SQLite enrichment phases, then builds the native
/// knowledge graph in CozoDB, computes centrality, and (if requested) runs
/// semantic enrichment. When `policy` is [`SqliteExtractPolicy::AlreadyRan`],
/// extract is skipped (caller already ran it); SCIP / KG / centrality still
/// run.
///
/// Returns the computed `CentralityStats` and optional SCIP augment result
/// so callers (e.g. `index --analyze-graph`) can surface counts without
/// recomputing. Returns zeroed stats if CozoDB is unavailable, so callers
/// degrade gracefully on platforms without graph storage.
///
/// SCIP: when `auto_scip` / `scip_path` is set, runs edge augment **only**
/// here after extract-or-skip and **before** `build_kg_native` +
/// `compute_centrality` (0095 §2.2b — exclusive with the main-mode site;
/// one augment site per invocation so SCIP is not fed into `infer_services`
/// on the graph path).
pub fn run_graph_analysis(
    indexer: &mut ProjectIndexer,
    policy: SqliteExtractPolicy,
    enable_semantic: bool,
    fast: bool,
    auto_scip: bool,
    scip_path: Option<PathBuf>,
    layout: Option<&Layout>,
) -> Result<(
    crate::index::centrality::CentralityStats,
    Option<crate::scip::ScipIndexJson>,
)> {
    let scip_requested = auto_scip || scip_path.is_some();
    // 0613: the repair generation this build may retire, read before any
    // graph input (callers that extract first capture it earlier).
    let observed_marker = indexer.take_graph_marker_snapshot();
    if indexer.cozo().is_none() {
        info!("CozoDB not available, skipping graph analysis (KG/centrality)");
        // SCIP edges live in SQLite only. When main mode deferred SCIP to this
        // path under --analyze-graph, still apply edges against the native floor
        // already present on the indexer.
        let scip_status = if scip_requested {
            let owned_layout;
            let layout_ref = if let Some(l) = layout {
                l
            } else {
                owned_layout = Layout::new(&indexer.repo_path);
                &owned_layout
            };
            let config = indexer.config.clone();
            Some(crate::scip::maybe_run_scip_augment(
                layout_ref,
                indexer.storage_mut(),
                &config,
                auto_scip,
                scip_path,
            ))
        } else {
            None
        };
        return Ok((
            crate::index::centrality::CentralityStats {
                entry_points_count: 0,
                symbols_computed: 0,
                max_reachable: 0,
            },
            scip_status,
        ));
    }
    // Light pre-flight: if the CozoDB store is reachable but empty, we still
    // want to run the pipeline because `observability diff` needs the
    // OpenSLO nodes loaded from the `observability/` directory.
    if let Some(cozo) = indexer.cozo() {
        let _ = cozo.node_count();
    }

    if policy == SqliteExtractPolicy::Run {
        indexer.skip_derived_rows();
        indexer.incremental_index()?;
        indexer.index_docs()?;
        indexer.index_topology()?;
        indexer.classify_and_build_call_graph()?;
        indexer.extract_routes()?;
        indexer.extract_data_models()?;
        indexer.extract_observability()?;
        indexer.extract_test_mappings()?;
        indexer.extract_ci_gates()?;
        indexer.extract_deploy_manifests()?;
        indexer.extract_env_schema()?;

        if indexer.config.coverage.service_inference_state()
            == crate::config::model::ServiceInferenceState::Enabled
        {
            indexer.infer_services()?;
        }
        indexer.clear_content_cache();
    }

    // SCIP augment after extract-or-skip, before KG + centrality (0095 §2.2b)
    let scip_json = if auto_scip || scip_path.is_some() {
        let owned_layout;
        let layout_ref = if let Some(l) = layout {
            l
        } else {
            owned_layout = Layout::new(&indexer.repo_path);
            &owned_layout
        };
        let config = indexer.config.clone();
        Some(crate::scip::maybe_run_scip_augment(
            layout_ref,
            indexer.storage_mut(),
            &config,
            auto_scip,
            scip_path,
        ))
    } else {
        None
    };

    indexer.build_kg_native(
        &indexer.config.local_model,
        &indexer.config.gemini,
        enable_semantic,
        fast,
    )?;
    let cent_stats = indexer.compute_centrality()?;

    // 0613: a completed Cozo graph build retires the staleness marker left by
    // `index --repair-metadata` (the no-Cozo early return above keeps it), but
    // only the generation it observed before reading its inputs: a repair
    // that committed meanwhile keeps its newer marker.
    if let Some(generation) = observed_marker
        && let Err(e) = indexer.storage().get_connection().execute(
            "DELETE FROM index_metadata WHERE key = 'graph_refresh_required' AND value = ?1",
            [generation],
        )
    {
        warn!("Could not clear the graph refresh marker: {e}");
    }

    Ok((cent_stats, scip_json))
}

pub fn build_kg_native(
    indexer: &ProjectIndexer,
    local_model_config: &crate::config::model::LocalModelConfig,
    gemini_config: &crate::config::model::GeminiConfig,
    enable_semantic: bool,
    fast: bool,
) -> Result<()> {
    let Some(cozo) = indexer.cozo() else {
        info!("CozoDB not available, skipping native KG build");
        return Ok(());
    };

    let stats = crate::index::graph_loader::build_native_graph(
        &indexer.storage,
        cozo,
        "native_kg",
        &indexer.config,
    )?;

    if enable_semantic {
        match super::discovery::get_semantic_sample_files(indexer) {
            Ok(sample_files) if !sample_files.is_empty() => {
                info!(
                    "Running semantic enrichment on {} sample files via LLM...",
                    sample_files.len()
                );
                let extractor = crate::ai::semantic_extractor::SemanticExtractor::new(
                    crate::ai::semantic_extractor::SemanticExtractorConfig {
                        fast,
                        ..Default::default()
                    },
                );
                match extractor.extract_batch(sample_files, local_model_config, gemini_config) {
                    Ok(result) => {
                        info!(
                            "Semantic extraction complete: {} nodes, {} edges ({} input tokens, {} output tokens)",
                            result.nodes.len(),
                            result.edges.len(),
                            result.input_tokens,
                            result.output_tokens,
                        );
                        if !result.parse_warnings.is_empty() {
                            warn!(
                                "Semantic extraction produced {} parse/validation warning(s): {:?}",
                                result.parse_warnings.len(),
                                result.parse_warnings
                            );
                        }
                        if let Err(e) =
                            crate::ai::semantic_extractor::SemanticExtractor::ingest_into_cozo(
                                &result,
                                cozo,
                                "semantic_kg",
                            )
                        {
                            warn!("Semantic extraction ingestion failed: {}", e);
                        }
                    }
                    Err(e) => {
                        warn!("Semantic extraction failed: {}", e);
                    }
                }
            }
            Ok(_) => {
                info!("No parsed source files found; skipping semantic enrichment.");
            }
            Err(e) => {
                warn!("Failed to collect semantic sample files: {}", e);
            }
        }
    } else {
        info!("Semantic enrichment skipped (pass --semantic to enable LLM-based extraction).");
    }

    let communities = crate::index::graph_loader::run_community_louvain(cozo)?;
    let node_count = cozo.node_count()?;
    let edge_count = cozo.edge_count()?;

    info!(
        "Native KG build complete: {} nodes, {} edges, {} communities ({} files, {} symbols)",
        node_count,
        edge_count,
        communities.len(),
        stats.files_indexed,
        stats.symbols_indexed
    );

    Ok(())
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use crate::config::model::Config;
    use crate::scip::ScipRunStatus;
    use crate::state::layout::Layout;
    use crate::state::storage::{StorageManager, connection::in_memory_storage};

    /// 0095 P3 / 0105 roll-in: when Cozo is unavailable but SCIP is requested,
    /// still attempt SQLite-side SCIP augment and return zeroed centrality +
    /// an explicit scip status (not silent skip of SCIP).
    #[rstest::rstest]
    #[case(false)]
    #[case(true)]
    fn scip_selection_graph_uses_explicit_import_with_and_without_cozo(#[case] cozo: bool) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root =
            camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp path");
        let layout = Layout::new(&root);
        let storage = if cozo {
            layout.ensure_state_dir().unwrap();
            StorageManager::init_with_layout(&layout).unwrap()
        } else {
            in_memory_storage()
        };
        assert_eq!(storage.cozo().is_some(), cozo);
        let config = Config::default();
        let missing = tmp.path().join("definitely-missing-0105.scip");
        let mut indexer = ProjectIndexer::new(storage, root, config);

        let (cent, scip) = run_graph_analysis(
            &mut indexer,
            SqliteExtractPolicy::AlreadyRan,
            false,
            true,
            true,
            Some(missing),
            Some(&layout),
        )
        .expect("SCIP import failure must be advisory with and without Cozo");

        assert_eq!(cent.entry_points_count, 0);
        assert_eq!(cent.symbols_computed, 0);
        assert_eq!(cent.max_reachable, 0);

        let scip = scip.expect("SCIP requested → Some(ScipIndexJson)");
        assert_eq!(
            serde_json::to_value(scip.selection.as_ref().unwrap()).unwrap(),
            serde_json::json!({
                "mode":"imported","selected_toolchain":null,"rows":[]
            })
        );
        // Missing path should fail (not invent success).
        assert!(
            matches!(scip.status, ScipRunStatus::Failed),
            "missing SCIP file should report failed; got {:?} msg={:?}",
            scip.status,
            scip.message
        );
    }

    fn graph_marker(indexer: &ProjectIndexer) -> Option<String> {
        indexer
            .storage()
            .get_connection()
            .query_row(
                "SELECT value FROM index_metadata WHERE key = 'graph_refresh_required'",
                [],
                |r| r.get(0),
            )
            .ok()
    }

    fn set_graph_marker(indexer: &ProjectIndexer) {
        indexer
            .storage()
            .get_connection()
            .execute(
                "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('graph_refresh_required', '2026-12-05T00:00:00Z')",
                [],
            )
            .expect("set marker");
    }

    /// 0613 DoD-9: a successful Cozo graph build clears the repair marker;
    /// without Cozo it stays.
    #[rstest::rstest]
    #[case::with_cozo(true)]
    #[case::without_cozo(false)]
    fn run_graph_analysis__repair_marker__cleared_only_by_cozo_build(#[case] cozo: bool) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root =
            camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp path");
        std::fs::create_dir_all(root.join("src")).expect("src");
        std::fs::write(
            root.join("src").join("lib.rs"),
            "pub fn a() {}
",
        )
        .expect("lib.rs");
        let layout = Layout::new(&root);
        let storage = if cozo {
            layout.ensure_state_dir().expect("state");
            StorageManager::init_with_layout(&layout).expect("storage")
        } else {
            in_memory_storage()
        };
        let mut indexer = ProjectIndexer::new(storage, root, Config::default());
        indexer.full_index().expect("index");
        set_graph_marker(&indexer);

        run_graph_analysis(
            &mut indexer,
            SqliteExtractPolicy::AlreadyRan,
            false,
            false,
            false,
            None,
            Some(&layout),
        )
        .expect("graph analysis");

        assert_eq!(graph_marker(&indexer).is_none(), cozo);
        if cozo {
            indexer.shutdown_storage().expect("shutdown");
        }
    }

    /// Round 2 P2: a graph build clears only the marker generation it
    /// observed before reading its inputs; a newer repair's marker stays.
    #[test]
    fn run_graph_analysis__newer_repair_marker__not_cleared() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root =
            camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp path");
        std::fs::create_dir_all(root.join("src")).expect("src");
        std::fs::write(root.join("src").join("lib.rs"), "pub fn a() {}\n").expect("lib.rs");
        let layout = Layout::new(&root);
        layout.ensure_state_dir().expect("state");
        let storage = StorageManager::init_with_layout(&layout).expect("storage");
        let mut indexer = ProjectIndexer::new(storage, root, Config::default());
        indexer.full_index().expect("index");
        // The build observed generation A; a repair then committed generation B.
        indexer.set_graph_marker_snapshot(Some("2026-12-05T00:00:00Z".to_string()));
        indexer
            .storage()
            .get_connection()
            .execute(
                "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('graph_refresh_required', '2026-12-05T09:00:00Z')",
                [],
            )
            .expect("newer marker");

        run_graph_analysis(
            &mut indexer,
            SqliteExtractPolicy::AlreadyRan,
            false,
            false,
            false,
            None,
            Some(&layout),
        )
        .expect("graph analysis");

        assert_eq!(
            graph_marker(&indexer).as_deref(),
            Some("2026-12-05T09:00:00Z"),
            "the newer repair marker must survive"
        );
        indexer.shutdown_storage().expect("shutdown");
    }

    /// 0613 DoD-9: plain indexing (`store_index_metadata`) keeps the marker.
    #[test]
    fn store_index_metadata__repair_marker__survives() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root =
            camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp path");
        std::fs::create_dir_all(root.join("src")).expect("src");
        std::fs::write(
            root.join("src").join("lib.rs"),
            "pub fn a() {}
",
        )
        .expect("lib.rs");
        let mut indexer = ProjectIndexer::new(in_memory_storage(), root, Config::default());
        set_graph_marker(&indexer);
        indexer.full_index().expect("full index");
        indexer.incremental_index().expect("incremental index");
        assert_eq!(
            graph_marker(&indexer).as_deref(),
            Some("2026-12-05T00:00:00Z")
        );
    }

    #[test]
    fn cozo_unavailable_without_scip_returns_none_scip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root =
            camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp path");
        let layout = Layout::new(&root);
        let storage = in_memory_storage();
        let config = Config::default();
        let mut indexer = ProjectIndexer::new(storage, root, config);

        let (cent, scip) = run_graph_analysis(
            &mut indexer,
            SqliteExtractPolicy::Run,
            false,
            true,
            false,
            None,
            Some(&layout),
        )
        .expect("ok");

        assert_eq!(cent.max_reachable, 0);
        assert!(scip.is_none());
    }
}
