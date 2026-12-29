mod check;
mod export_docs;

use super::IndexArgs;
use super::graph::{execute_contracts_index, execute_docs_index};
use super::output::{IndexOutputStats, print_human_output, print_json_output};
use super::repair::{RepairRequest, run_repair_metadata_in};
use super::semantic::{emit_semantic_json, execute_semantic_dry_run, execute_semantic_index};
use crate::commands::helpers::get_layout;
use crate::config::load::load_config;
use crate::index::derived_steps::{self, RunFlags, StepStats};
use crate::index::{ProjectIndexer, ServiceIndexStats};
use crate::scip::maybe_run_scip_augment;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use camino::Utf8PathBuf;
use check::execute_check_mode;
use export_docs::execute_export_docs_mode;
use miette::Result;
use tracing::{info, warn};

/// Mode-combination matrix for `ledgerful index`.
///
/// The order is critical and must be preserved:
/// 1. `--semantic-dry-run` preempts everything and returns.
/// 2. `--repair-metadata` returns.
/// 3. `--check` reports and returns. It writes nothing, and names the options
///    beside it that write as not run.
/// 4. First parts, in this order: `--docs`, then `--semantic` (without
///    `--analyze-graph`; with it, semantic enrichment is part of graph
///    analysis). A failure stops the run.
/// 5. Without another step they end the run. Another step is `--analyze-graph`,
///    `--contracts`, `--export-docs`, `--scip` or `--auto-scip`, and for
///    `--docs` without `--semantic` also `--full` or `--incremental`, which
///    beside `--semantic` only choose its mode (0161).
/// 6. Main path:
///    - `--incremental` / default full → full indexing pipeline.
///    - SCIP augment (`--auto-scip` / `--scip PATH`) is **mutually exclusive**
///      per call site (spec §2.2b): without `--analyze-graph`, only after
///      `build_call_graph()`; with `--analyze-graph`, only inside
///      `run_graph_analysis` after extract-or-skip (never both). SCIP never
///      replaces the native index.
///    - `--analyze-graph` inside main path → centrality + KG build.
///    - `--contracts` inside main path → contract indexing.
///    - `--export-docs` inside main path → doc export.
///
/// Under `--json` stdout holds one document: that of the last part.
pub fn execute_index(args: IndexArgs) -> Result<()> {
    let layout = get_layout()?;
    let config = load_config(&layout).unwrap_or_else(|err| {
        warn!("Failed to load config: {err}. Using defaults.");
        crate::config::model::Config::default()
    });

    // ── Mode 1: semantic dry-run (highest precedence) ──────────────────────
    if let Some(dry_run_opt) = args.semantic_dry_run {
        return execute_semantic_dry_run(&layout, &config, args.concurrency, dry_run_opt);
    }

    // ── Mode: Repair Metadata (0613) ───────────────────────────────────────
    // Before any write-mode storage open: the repair opens SQLite read-only for
    // the preview and writes only after a verified backup.
    if args.repair_metadata {
        return run_repair_metadata_in(
            &layout,
            &config,
            RepairRequest {
                dry_run: args.dry_run,
                yes: args.yes,
                json: args.json,
            },
        );
    }

    // An unknown `--doc-type` name stops the run before it writes anything.
    let documents = if args.export_docs && !args.check {
        crate::docs::export::select(args.doc_type.as_deref())?
    } else {
        Vec::new()
    };

    // A `.ledgerful` without `state/` (a copied config, a cleaned folder) is
    // completed here; SQLite cannot create the folder of its file.
    if layout.state_dir.exists() {
        layout.ensure_state_tree()?;
    }

    let db_path = layout.state_subdir().join("ledger.db");
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let repo_path = layout.root.clone();

    // ── Mode: check (0839: before the modes that write) ────────────────────
    if args.check {
        let not_run = not_run_by_check(&args);
        if !not_run.is_empty() {
            eprintln!(
                "Not run beside --check, which writes nothing: {}",
                not_run.join(", ")
            );
        }
        let mut indexer = ProjectIndexer::new(storage, repo_path, config);
        return execute_check_mode(&mut indexer, &args);
    }

    // ── SCIP is no longer an early-return mode (0095) ─────────────────────
    // `--auto-scip` and `--scip PATH` are handled inside execute_main_mode
    // (no-graph) or exclusively inside run_graph_analysis (--analyze-graph).

    let semantic_first = args.semantic && !args.analyze_graph;
    let main_follows = has_main_path_step(&args);

    // ── First part: docs ───────────────────────────────────────────────────
    if args.docs {
        let report = execute_docs_index(&layout, &storage)?;
        let followed = semantic_first || main_follows;
        report.emit(args.json, followed)?;
        if !followed {
            return Ok(());
        }
    }

    // ── First part: semantic ───────────────────────────────────────────────
    // 0161: pass raw force_full / force_incremental / json (do not collapse Auto).
    if semantic_first {
        let report = execute_semantic_index(
            &layout,
            storage,
            &config,
            args.full,
            args.incremental,
            args.concurrency,
            args.json,
        )?;
        if let Some(report) = report {
            emit_semantic_json(&report, main_follows)?;
        }
        if !main_follows {
            return Ok(());
        }
        storage = StorageManager::init_with_layout(&layout)?;
    }

    let contracts_db_path = if args.contracts {
        Some(db_path.clone())
    } else {
        None
    };

    let mut indexer = ProjectIndexer::new(storage, repo_path.clone(), config.clone());

    // ── Main indexing pipeline (check / incremental / full / graph / export) ─
    execute_main_mode(
        &mut indexer,
        &args,
        &layout,
        &config,
        contracts_db_path,
        &documents,
    )
}

/// Whether `args` ask for a step that only the main path has.
fn has_main_path_step(args: &IndexArgs) -> bool {
    args.analyze_graph
        || args.contracts
        || args.export_docs
        || args.scip.is_some()
        || args.auto_scip
        || (args.docs && !args.semantic && (args.full || args.incremental))
}

/// The options of `args` that write, which `--check` does not do.
fn not_run_by_check(args: &IndexArgs) -> Vec<&'static str> {
    [
        ("--full", args.full),
        ("--incremental", args.incremental),
        ("--analyze-graph", args.analyze_graph),
        ("--docs", args.docs),
        ("--semantic", args.semantic),
        ("--contracts", args.contracts),
        ("--scip", args.scip.is_some()),
        ("--auto-scip", args.auto_scip),
        ("--export-docs", args.export_docs),
    ]
    .into_iter()
    .filter_map(|(option, given)| given.then_some(option))
    .collect()
}

/// Main indexing pipeline: incremental/full index, all extraction phases,
/// contracts, search index rebuild, output formatting, and doc export.
fn execute_main_mode(
    indexer: &mut ProjectIndexer,
    args: &IndexArgs,
    layout: &Layout,
    config: &crate::config::model::Config,
    contracts_db_path: Option<Utf8PathBuf>,
    documents: &[&str],
) -> Result<()> {
    // ── Sub-mode: incremental or full index ──────────────────────────────
    // Graph path still collapses: only explicit `-i` without `--full` is incremental.
    if args.analyze_graph {
        // 0613: record the repair generation before any graph input is read.
        indexer.capture_graph_marker();
    }
    // The extractors below build the derived tables for the whole project.
    indexer.skip_derived_rows();
    let stats = if args.incremental && !args.full {
        indexer.incremental_index()?
    } else {
        indexer.full_index()?
    };

    // Backfill git metadata (last_touched_at, last_contributor) in
    // project_files (Track TA30). Skips the git walk if no NULL rows.
    if let Err(e) = indexer.backfill_git_metadata() {
        tracing::warn!("Git metadata backfill failed (non-fatal): {}", e);
    }

    // Index documentation files
    let doc_stats = indexer.index_docs()?;

    // Index directory topology
    let topo_stats = indexer.index_topology()?;

    // 0733: the call graph, routes, data models and observability steps are
    // skipped together when nothing that they read or wrote changed.
    let program = derived_steps::current_program();
    let flags = RunFlags {
        incremental: args.incremental,
        full: args.full,
        analyze_graph: args.analyze_graph,
        scip: args.scip.is_some(),
        auto_scip: args.auto_scip,
    };
    let conn = indexer.storage().get_connection();
    let done = derived_steps::decide(conn, flags, program.as_deref()).ok();
    let pending = match done {
        Some(_) => None,
        None => derived_steps::begin(conn, flags, program.as_deref())?,
    };
    let up_to_date_steps: &'static [&'static str] = if done.is_some() {
        &derived_steps::STEP_NAMES
    } else {
        &[]
    };

    // Classify entry points and build the call graph
    let (ep_stats, cg_stats) = match &done {
        Some(done) => (done.entrypoints.clone(), done.call_graph.clone()),
        None => indexer.classify_and_build_call_graph()?,
    };

    // ── SCIP augment (0095 §2.2b): mutually exclusive call sites ────────
    // - without --analyze-graph → only here, after build_call_graph
    // - with --analyze-graph → only inside run_graph_analysis after
    //   extract-or-skip (one augment site per invocation; do not feed SCIP
    //   into infer_services on the graph path)
    let scip_json = if args.analyze_graph {
        let mut deferred = crate::scip::ScipIndexJson::did_not_run();
        if args.auto_scip || args.scip.is_some() {
            deferred.message =
                Some("SCIP deferred to --analyze-graph pass (after infer_services)".to_string());
        }
        deferred
    } else {
        maybe_run_scip_augment(
            layout,
            indexer.storage_mut(),
            config,
            args.auto_scip,
            args.scip.clone(),
        )
    };

    let steps = match done {
        Some(done) => done,
        None => {
            let steps = StepStats {
                entrypoints: ep_stats,
                call_graph: cg_stats,
                routes: indexer.extract_routes()?,
                data_models: indexer.extract_data_models()?,
                observability: indexer.extract_observability()?,
            };
            if let Some(pending) = pending {
                let conn = indexer.storage().get_connection();
                derived_steps::finish(conn, layout.root.as_std_path(), &pending, &steps);
            }
            steps
        }
    };

    // Extract test-to-symbol mappings
    let tm_stats = indexer.extract_test_mappings()?;

    // Extract CI/CD workflow gates
    let ci_stats = indexer.extract_ci_gates()?;

    indexer.extract_deploy_manifests()?;

    // Extract env schema (declarations and references)
    let env_stats = indexer.extract_env_schema()?;

    // Infer service boundaries
    let service_stats = if config.coverage.service_inference_state()
        == crate::config::model::ServiceInferenceState::Enabled
    {
        indexer.infer_services()?
    } else {
        info!("Service inference disabled by coverage.services config.");
        ServiceIndexStats {
            services_inferred: 0,
            files_assigned: 0,
        }
    };

    indexer.clear_content_cache();

    // Compute centrality if requested
    let (cent_stats, scip_json) = if args.analyze_graph {
        let (cent, scip_from_graph) = crate::index::run_graph_analysis(
            indexer,
            crate::index::SqliteExtractPolicy::AlreadyRan,
            args.semantic,
            args.fast,
            args.auto_scip,
            args.scip.clone(),
            Some(layout),
        )?;
        // Prefer the graph-pass SCIP result when analyze-graph ran (final edges).
        (cent, scip_from_graph.unwrap_or(scip_json))
    } else {
        info!("Centrality computation skipped (use --analyze-graph to enable).");
        (
            crate::index::centrality::CentralityStats {
                entry_points_count: 0,
                symbols_computed: 0,
                max_reachable: 0,
            },
            scip_json,
        )
    };

    let contracts_summary: Option<crate::contracts::index::ContractsIndexSummary> =
        if let Some(ref db_path) = contracts_db_path {
            Some(execute_contracts_index(
                layout,
                db_path.as_std_path(),
                args.json,
            )?)
        } else {
            None
        };

    // Update Tantivy search index (full-text search; no incremental FTS API)
    let index_path = layout.search_index_dir();
    crate::search::rebuild_tantivy_index(layout)?;

    // Verify search index integrity on disk
    let engine = crate::search::TantivySearchEngine::open_or_create(index_path.as_std_path())?;
    engine.verify_index_integrity(index_path.as_std_path())?;

    // ── Output formatting ──────────────────────────────────────────────────
    let output_stats = IndexOutputStats {
        stats,
        doc_stats,
        topo_stats,
        ep_stats: steps.entrypoints,
        service_stats,
        cg_stats: steps.call_graph,
        route_stats: steps.routes,
        dm_stats: steps.data_models,
        obs_stats: steps.observability,
        up_to_date_steps,
        tm_stats,
        ci_stats,
        env_stats,
        cent_stats,
        contracts_summary,
        analyze_graph: args.analyze_graph,
        scip: Some(scip_json),
    };
    if args.json {
        print_json_output(&output_stats)?;
    } else {
        print_human_output(&output_stats);
    }

    // ── Sub-mode: export-docs ────────────────────────────────────────────
    if args.export_docs {
        execute_export_docs_mode(indexer, layout, documents, args.json)?;
    }

    Ok(())
}
