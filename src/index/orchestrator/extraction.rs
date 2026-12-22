use super::ProjectIndexer;
use crate::index::call_graph::CallGraphBuilder;
use crate::index::ci_gates::CIGateExtractor;
use crate::index::data_models::DataModelExtractor;
use crate::index::deploy_manifests::DeployManifestExtractor;
use crate::index::env_schema::EnvSchemaIndexer;
use crate::index::observability::ObservabilityExtractor;
use crate::index::routes::RouteExtractor;
use crate::index::test_mapping::TestMapper;
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use std::path::PathBuf;

/// Set in `index_metadata` once a call graph was built, so that a project without
/// a single call is not told to build it again. Indexing a file again removes it,
/// because that drops the edges of the file and does not build new ones.
pub(crate) const CALL_GRAPH_BUILT_KEY: &str = "call_graph_built";

pub fn build_call_graph(
    indexer: &ProjectIndexer,
) -> Result<crate::index::call_graph::CallGraphStats> {
    let stats = CallGraphBuilder::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .with_content_cache(indexer.content_cache())
    .build()?;
    indexer
        .storage
        .get_connection()
        .execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) VALUES (?1, '1')",
            [CALL_GRAPH_BUILT_KEY],
        )
        .into_diagnostic()?;
    Ok(stats)
}

pub fn extract_routes(indexer: &ProjectIndexer) -> Result<crate::index::routes::RouteStats> {
    RouteExtractor::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .with_content_cache(indexer.content_cache())
    .extract()
}

pub fn clear_routes(indexer: &ProjectIndexer, file_ids: &[i64]) -> Result<()> {
    RouteExtractor::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .clear_routes(file_ids)
}

pub fn extract_data_models(
    indexer: &ProjectIndexer,
) -> Result<crate::index::data_models::DataModelStats> {
    DataModelExtractor::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .with_content_cache(indexer.content_cache())
    .extract()
}

pub fn clear_data_models(indexer: &ProjectIndexer, file_ids: &[i64]) -> Result<()> {
    DataModelExtractor::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .clear_data_models(file_ids)
}

pub fn extract_observability(
    indexer: &ProjectIndexer,
) -> Result<crate::index::observability::ObservabilityStats> {
    ObservabilityExtractor::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .with_content_cache(indexer.content_cache())
    .extract()
}

pub fn extract_test_mappings(
    indexer: &ProjectIndexer,
) -> Result<crate::index::test_mapping::TestMappingStats> {
    TestMapper::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .with_content_cache(indexer.content_cache())
    .extract()
}

pub fn extract_ci_gates(indexer: &ProjectIndexer) -> Result<crate::index::ci_gates::CIGateStats> {
    CIGateExtractor::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .extract()
}

pub fn extract_deploy_manifests(
    indexer: &ProjectIndexer,
) -> Result<crate::index::deploy_manifests::DeployManifestStats> {
    DeployManifestExtractor::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
        indexer.config.coverage.deploy.patterns.clone(),
    )
    .extract()
}

pub fn extract_env_schema(
    indexer: &ProjectIndexer,
) -> Result<crate::index::env_schema::EnvSchemaStats> {
    EnvSchemaIndexer::new(
        &indexer.storage,
        indexer.repo_path.as_std_path().to_path_buf(),
    )
    .extract()
}

pub fn get_all_call_edges(
    indexer: &ProjectIndexer,
) -> Result<Vec<crate::index::call_graph::CallEdge>> {
    get_all_call_edges_from_storage(&indexer.storage)
}

pub fn get_all_call_edges_from_storage(
    storage: &StorageManager,
) -> Result<Vec<crate::index::call_graph::CallEdge>> {
    use crate::index::call_graph::{CallEdge, CallKind, ResolutionStatus};
    let conn = storage.get_connection();
    let mut stmt = conn.prepare("SELECT COALESCE(ps_caller.qualified_name, ps_caller.symbol_name), pf_caller.file_path, COALESCE(ps_callee.qualified_name, ps_callee.symbol_name), pf_callee.file_path, se.call_kind, se.resolution_status, se.confidence, se.evidence FROM structural_edges se JOIN project_symbols ps_caller ON se.caller_symbol_id = ps_caller.id JOIN project_files pf_caller ON se.caller_file_id = pf_caller.id LEFT JOIN project_symbols ps_callee ON se.callee_symbol_id = ps_callee.id LEFT JOIN project_files pf_callee ON se.callee_file_id = pf_callee.id").into_diagnostic()?;
    let edges = stmt
        .query_map([], |row| {
            Ok(CallEdge {
                caller_name: row.get(0)?,
                caller_file: PathBuf::from(row.get::<_, String>(1)?),
                callee_name: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                callee_file: row.get::<_, Option<String>>(3)?.map(PathBuf::from),
                call_kind: match row.get::<_, String>(4)?.as_str() {
                    "METHOD_CALL" => CallKind::MethodCall,
                    "TRAIT_DISPATCH" => CallKind::TraitDispatch,
                    "DYNAMIC" => CallKind::Dynamic,
                    "EXTERNAL" => CallKind::External,
                    _ => CallKind::Direct,
                },
                resolution_status: match row.get::<_, String>(5)?.as_str() {
                    "AMBIGUOUS" => ResolutionStatus::Ambiguous,
                    "UNRESOLVED" => ResolutionStatus::Unresolved,
                    "CAPPED" => ResolutionStatus::Capped,
                    _ => ResolutionStatus::Resolved,
                },
                confidence: row.get(6)?,
                evidence: row.get(7)?,
            })
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    Ok(edges)
}
