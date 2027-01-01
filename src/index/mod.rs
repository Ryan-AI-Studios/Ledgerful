pub mod advisories;
pub mod analysis;
pub mod ast_worker;
/// File-scope import/mod bindings for call resolution (0092).
pub mod bindings;
pub(crate) mod call_facts;
pub mod call_graph;
pub mod centrality;
pub mod ci_gates;
pub mod content_cache;
pub(crate) mod data_model_query;
pub mod data_models;
pub mod deploy_manifests;
pub(crate) mod derived_rows;
pub(crate) mod derived_steps;
pub mod docs;
pub(crate) mod durable_tables;
pub mod entrypoint;
pub mod env_patterns;
pub mod env_schema;
pub mod git_worker;
pub mod graph_commit;
pub mod graph_loader;
pub mod graph_worker;
pub(crate) mod import_sites;
pub(crate) mod incoming_calls;
pub mod incremental;
pub mod languages;
pub mod metrics;
pub mod migrations;
pub(crate) mod module_exports;
/// Module path derivation from source file paths (0092).
pub mod module_path;
pub(crate) mod nesting;
pub mod normalize;
pub mod observability;
pub mod orchestrator;
mod parallel_steps;
pub(crate) mod python_builtins;
pub(crate) mod query_cache;
#[cfg(test)]
mod recovery_boundary;
pub mod references;
/// Bounded in-order reassembly of parallel parse results (0619).
pub(crate) mod reorder;
/// Shared call-graph callee resolution (full + incremental paths).
pub mod resolve;
pub(crate) mod route_identity;
mod route_prefixes;
pub mod routes;
pub mod rows;
pub mod runtime_usage;
/// Function/method signature extraction (not Ed25519 ledger crypto — see module docs).
pub mod signature;
pub mod staleness;
pub(crate) mod std_methods;
pub mod storage;
/// Per-surface freshness rows for inspection (0313).
pub mod surface_freshness;
pub mod symbols;
pub mod syntax_tree;
pub(crate) mod test_links;
pub mod test_mapping;
pub(crate) mod test_modules;
pub mod topology;
pub mod types;
pub(crate) mod unnamed_tests;
pub mod walker;
pub mod worker_pool;

pub use orchestrator::{
    BATCH_SIZE, BINARY_EXTENSIONS, MAX_FILES, PARSER_VERSION, SUPPORTED_EXTENSIONS,
};
pub use orchestrator::{
    IndexStats, IndexStatus, ProjectIndexer, ServiceIndexStats, preview_inferred_services,
};
pub use staleness::{
    AutoIndexAction, ContentHashDrift, StalenessWarning, apply_content_drift_override,
    check_index_staleness, count_content_hash_drift, is_non_interactive, mark_index_stale,
    plan_auto_index_action, print_staleness_warning, try_auto_index, warn_if_stale,
};
pub use types::{ProjectFile, ProjectSymbol, symbol_to_project_symbol};

/// Re-export the shared graph-analysis driver so commands like `scan --impact`
/// can invoke the same `--analyze-graph` logic that the `index` CLI uses.
pub use orchestrator::graph::{SqliteExtractPolicy, run_graph_analysis};
