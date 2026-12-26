use super::ProjectIndexer;
use crate::index::entrypoint::{
    EntrypointKind, EntrypointStats, detect_python_entrypoints, detect_rust_entrypoints,
    detect_typescript_entrypoints,
};
use crate::index::parallel_steps::map_in_order;
use crate::index::topology::{DirectoryRole, TopologyIndexStats, classify_directory};
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};

pub fn index_topology(indexer: &mut ProjectIndexer) -> Result<TopologyIndexStats> {
    let all_files = super::discovery::discover_files(indexer)?;
    let now = chrono::Utc::now().to_rfc3339();
    let mut dir_files: HashMap<String, Vec<String>> = HashMap::new();
    for file_path in &all_files {
        let relative = file_path
            .strip_prefix(&indexer.repo_path)
            .unwrap_or(file_path);
        if let Some(parent) = relative.parent() {
            let dir = parent.to_string().replace('\\', "/");
            if !dir.is_empty() {
                dir_files.entry(dir).or_default().push(relative.to_string());
            }
        }
    }
    let mut all_dirs: HashSet<String> = dir_files.keys().cloned().collect();
    for dir in dir_files.keys() {
        let mut current = dir.as_str();
        while let Some(parent) = std::path::Path::new(current)
            .parent()
            .and_then(|p| p.to_str())
        {
            if !parent.is_empty() && !all_dirs.contains(parent) {
                all_dirs.insert(parent.to_string());
            }
            current = parent;
        }
    }
    let mut directories_classified = 0usize;
    let mut unclassified = 0usize;
    let mut role_counts: HashMap<DirectoryRole, usize> = HashMap::new();
    let conn = indexer.storage.get_connection_mut();
    for dir_path in &all_dirs {
        let files: Vec<&str> = dir_files
            .get(dir_path)
            .map(|v| v.iter().map(|s| s.as_str()).collect())
            .unwrap_or_default();
        if let Some(classification) = classify_directory(dir_path, &files) {
            conn.execute("INSERT OR REPLACE INTO project_topology (dir_path, role, confidence, evidence, last_indexed_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![dir_path, classification.role.as_str(), classification.confidence, classification.evidence, now]).into_diagnostic()?;
            *role_counts.entry(classification.role).or_insert(0) += 1;
            directories_classified += 1;
        } else {
            unclassified += 1;
        }
    }

    // K4: Run marker-based boundary detection and persist to CozoDB
    index_service_boundaries(indexer)?;

    Ok(TopologyIndexStats {
        directories_classified,
        unclassified,
        role_counts,
    })
}

/// K4: Scan the repository for manifest-based service boundaries and store them in
/// the `service_roots` CozoDB relation. Also scans source files for HTTP client
/// calls and stores inter-service communication edges in `service_dependencies`.
pub fn index_service_boundaries(indexer: &mut ProjectIndexer) -> Result<()> {
    use crate::coverage::services::{BoundaryDetector, detect_http_client_calls};
    use cozo::{DataValue, ScriptMutability};
    use std::collections::BTreeMap;

    let cozo = match indexer.cozo() {
        Some(c) => c,
        None => return Ok(()), // CozoDB not available — skip silently
    };

    let now = chrono::Utc::now().to_rfc3339();
    let root = indexer.repo_path.as_std_path();

    // 1. Detect service boundaries via manifest markers
    let detector = BoundaryDetector::new(root);
    let boundaries = detector.detect();

    // Clear previous service_roots for a clean re-index
    let _ = cozo.run_script("?[name, dir_path, marker_kind, confidence, last_indexed_at] := *service_roots{name, dir_path, marker_kind, confidence, last_indexed_at} :rm service_roots {name}");

    for boundary in &boundaries {
        let dir_str = boundary
            .dir_path
            .strip_prefix(root)
            .unwrap_or(&boundary.dir_path)
            .to_string_lossy()
            .replace('\\', "/");

        let mut params: BTreeMap<String, DataValue> = BTreeMap::new();
        params.insert(
            "name".to_string(),
            DataValue::Str(boundary.name.clone().into()),
        );
        params.insert(
            "dir_path".to_string(),
            DataValue::Str(dir_str.clone().into()),
        );
        params.insert(
            "marker_kind".to_string(),
            DataValue::Str(boundary.marker.as_str().into()),
        );
        params.insert(
            "confidence".to_string(),
            DataValue::from(boundary.confidence),
        );
        params.insert("ts".to_string(), DataValue::Str(now.clone().into()));

        let script = "?[name, dir_path, marker_kind, confidence, last_indexed_at] <- [[$name, $dir_path, $marker_kind, $confidence, $ts]] :put service_roots";
        annotate_cozo_put(
            cozo.run_script_with_params(script, params, ScriptMutability::Mutable),
            "partial KG failure: failed to put service_roots row",
        )?;
    }

    tracing::debug!("K4: Indexed {} service boundaries", boundaries.len());

    // 2. Scan source files for HTTP client call patterns
    // Include go + D2 C/C++ so service-edge scans match other source gates.
    let source_extensions = [
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "py", "go", //
        "c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx", "h++",
    ];
    let all_files = super::discovery::discover_files(indexer)?;

    // Build a map from dir-prefix → service name for resolution
    let service_map: Vec<(String, String)> = boundaries
        .iter()
        .map(|b| {
            let dir_str = b
                .dir_path
                .strip_prefix(root)
                .unwrap_or(&b.dir_path)
                .to_string_lossy()
                .replace('\\', "/");
            (dir_str, b.name.clone())
        })
        .collect();

    let cozo = match indexer.cozo() {
        Some(c) => c,
        None => return Ok(()),
    };

    // Clear previous service_dependencies
    let _ = cozo.run_script("?[caller_service, callee_service, pattern, call_kind, confidence, last_indexed_at] := *service_dependencies{caller_service, callee_service, pattern, call_kind, confidence, last_indexed_at} :rm service_dependencies {caller_service, callee_service}");

    let mut dep_edges: std::collections::HashSet<(String, String, String)> =
        std::collections::HashSet::new();

    for file_path in &all_files {
        let ext = file_path.as_str().rsplit('.').next().unwrap_or("");
        if !source_extensions.contains(&ext) {
            continue;
        }

        let relative = file_path
            .strip_prefix(&indexer.repo_path)
            .unwrap_or(file_path)
            .to_string()
            .replace('\\', "/");

        let caller_service = resolve_service_for_path(&relative, &service_map);

        let content = match crate::util::fs::read_to_string_with_encoding(file_path.as_std_path()) {
            Ok(c) => c,
            Err(_) => continue,
        };

        let calls = detect_http_client_calls(&relative, &content);
        for call in calls {
            if let Some(ref caller) = caller_service {
                let edge_key = (
                    caller.clone(),
                    call.call_kind.clone(),
                    call.target_pattern.clone(),
                );
                if dep_edges.insert(edge_key) {
                    let mut params: BTreeMap<String, DataValue> = BTreeMap::new();
                    params.insert(
                        "caller_service".to_string(),
                        DataValue::Str(caller.clone().into()),
                    );
                    // Resolve callee_service by trying to match the target pattern against known routes
                    let mut callee_service = call.call_kind.clone(); // fallback
                    let conn = indexer.storage.get_connection();
                    if let Ok(mut stmt) =
                        conn.prepare("SELECT handler_file_id, path_pattern FROM api_routes")
                    {
                        #[allow(clippy::collapsible_if)]
                        if let Ok(mut rows) = stmt.query([]) {
                            while let Ok(Some(row)) = rows.next() {
                                let handler_file_id: i64 = row.get(0).unwrap_or(0);
                                let path_pattern: String = row.get(1).unwrap_or_default();
                                if !path_pattern.is_empty()
                                    && call.target_pattern.contains(&path_pattern)
                                {
                                    if let Ok(file_path) = conn.query_row(
                                        "SELECT file_path FROM project_files WHERE id = ?1",
                                        [handler_file_id],
                                        |r| r.get::<_, String>(0),
                                    ) {
                                        if let Some(resolved) =
                                            resolve_service_for_path(&file_path, &service_map)
                                        {
                                            callee_service = resolved;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    params.insert(
                        "callee_service".to_string(),
                        DataValue::Str(callee_service.into()),
                    );
                    params.insert(
                        "pattern".to_string(),
                        DataValue::Str(call.target_pattern.into()),
                    );
                    params.insert(
                        "call_kind".to_string(),
                        DataValue::Str(call.call_kind.into()),
                    );
                    params.insert("confidence".to_string(), DataValue::from(call.confidence));
                    params.insert("ts".to_string(), DataValue::Str(now.clone().into()));

                    let script = "?[caller_service, callee_service, pattern, call_kind, confidence, last_indexed_at] <- [[$caller_service, $callee_service, $pattern, $call_kind, $confidence, $ts]] :put service_dependencies";
                    annotate_cozo_put(
                        cozo.run_script_with_params(script, params, ScriptMutability::Mutable),
                        "partial KG failure: failed to put service_dependencies row",
                    )?;
                }
            }
        }
    }

    Ok(())
}

/// Resolve the service name for a source file path using the service map.
fn resolve_service_for_path(file_path: &str, service_map: &[(String, String)]) -> Option<String> {
    // Find the longest matching prefix (deepest service root wins)
    let mut best: Option<(&str, &str)> = None;
    for (dir, name) in service_map {
        if file_path.starts_with(dir.as_str()) || (dir.is_empty() || dir == ".") {
            let should_replace = match best {
                None => true,
                Some((best_dir, _)) => dir.len() > best_dir.len(),
            };
            if should_replace {
                best = Some((dir.as_str(), name.as_str()));
            }
        }
    }
    best.map(|(_, n)| n.to_string())
}

/// Indexing a file again resets the entry points of its symbols. Every call graph
/// build runs this first (0715): reachability starts from the entry points.
pub fn classify_entrypoints(indexer: &ProjectIndexer) -> Result<EntrypointStats> {
    let conn = indexer.storage.get_connection();
    let mut stmt = conn.prepare("SELECT id, file_id, symbol_name, symbol_kind, is_public, metadata FROM project_symbols ORDER BY file_id").into_diagnostic()?;
    let rows: Vec<(i64, i64, String, String, bool, Option<String>)> = stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get::<_, i32>(4)? != 0,
                row.get(5)?,
            ))
        })
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(stmt);

    #[allow(clippy::type_complexity)]
    let mut file_symbols: HashMap<i64, Vec<(i64, String, String, bool, Option<String>)>> =
        HashMap::new();
    for (id, file_id, name, kind, is_public, metadata) in &rows {
        file_symbols.entry(*file_id).or_default().push((
            *id,
            name.clone(),
            kind.clone(),
            *is_public,
            metadata.clone(),
        ));
    }

    let mut path_stmt = conn
        .prepare("SELECT id, file_path, language FROM project_files")
        .into_diagnostic()?;
    let path_rows: Vec<(i64, String, Option<String>)> = path_stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(path_stmt);

    let mut file_paths: HashMap<i64, String> = HashMap::new();
    for (id, path, _lang) in &path_rows {
        file_paths.insert(*id, path.clone());
    }

    let mut stats = EntrypointStats::default();
    let now = chrono::Utc::now().to_rfc3339();
    let mut updates = Vec::new();

    let jobs: Vec<_> = file_symbols
        .iter()
        .filter_map(|(file_id, symbols)| {
            let file_path = file_paths.get(file_id)?.as_str();
            let file_lang = path_rows
                .iter()
                .find(|(id, _, _)| id == file_id)
                .and_then(|(_, _, lang)| lang.as_deref());
            Some((symbols, file_path, file_lang))
        })
        .collect();
    let repo_path = &indexer.repo_path;

    map_in_order(
        &jobs,
        |&(symbols, file_path, file_lang)| -> Option<_> {
            let full_path = repo_path.join(file_path);
            let content =
                crate::util::fs::read_to_string_with_encoding(full_path.as_std_path()).ok()?;

            // Positions of the symbols that are left out, to warn about in order.
            let mut unknown = Vec::new();
            let mut sym_vec: Vec<crate::index::symbols::Symbol> = Vec::new();
            for (position, (_, name, kind, is_public, metadata)) in symbols.iter().enumerate() {
                let Some(parsed_kind) = crate::index::symbols::SymbolKind::parse(kind) else {
                    unknown.push(position);
                    continue;
                };
                sym_vec.push(crate::index::symbols::Symbol {
                    name: name.clone(),
                    kind: parsed_kind,
                    is_public: *is_public,
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start: None,
                    line_end: None,
                    qualified_name: None,
                    byte_start: None,
                    byte_end: None,
                    entrypoint_kind: None,
                    metadata: metadata
                        .as_ref()
                        .and_then(|m| serde_json::from_str(m).ok())
                        .unwrap_or_default(),
                });
            }

            let classifications = match file_lang {
                Some("Rust") => detect_rust_entrypoints(&content, &sym_vec),
                Some("TypeScript") | Some("JavaScript") => {
                    detect_typescript_entrypoints(&content, &sym_vec, file_path)
                }
                Some("Python") => detect_python_entrypoints(&content, &sym_vec, file_path),
                _ => Vec::new(),
            };
            Some((unknown, classifications))
        },
        |&(symbols, file_path, _), found| {
            let Some((unknown, classifications)) = found else {
                return Ok(());
            };
            for (_, name, kind, _, _) in unknown.iter().filter_map(|at| symbols.get(*at)) {
                // Warns about the unknown kind.
                symbol_kind_for_entrypoint(kind, name, file_path);
            }
            for class in classifications {
                // Of a function and its test with one name, the mark says which.
                let is_test = class.kind == EntrypointKind::Test;
                let named = || {
                    symbols
                        .iter()
                        .filter(|(_, name, _, _, _)| name == &class.symbol_name)
                };
                let db_id = named()
                    .find(|(_, _, _, _, metadata)| has_test_mark(metadata.as_deref()) == is_test)
                    .or_else(|| named().next())
                    .map(|(id, _, _, _, _)| *id);
                if let Some(id) = db_id {
                    match class.kind {
                        EntrypointKind::Entrypoint => stats.entrypoints += 1,
                        EntrypointKind::Handler => stats.handlers += 1,
                        EntrypointKind::PublicApi => stats.public_apis += 1,
                        EntrypointKind::Test => stats.tests += 1,
                        EntrypointKind::Ffi => stats.ffi += 1,
                        EntrypointKind::Macro => stats.macros += 1,
                        EntrypointKind::Internal => stats.internal += 1,
                    }
                    updates.push((id, class));
                }
            }
            Ok(())
        },
    )?;

    // One short write after all files were read.
    let tx = conn.unchecked_transaction().into_diagnostic()?;
    {
        let mut update = tx
            .prepare("UPDATE project_symbols SET entrypoint_kind = ?1, confidence = ?2, evidence = ?3, last_indexed_at = ?4 WHERE id = ?5")
            .into_diagnostic()?;
        for (id, class) in &updates {
            update
                .execute(rusqlite::params![
                    class.kind.as_str(),
                    class.confidence,
                    class.evidence,
                    now,
                    id
                ])
                .into_diagnostic()?;
        }
    }
    tx.commit().into_diagnostic()?;
    Ok(stats)
}

/// Whether the metadata of a Rust function says that it is a `#[test]`.
fn has_test_mark(metadata: Option<&str>) -> bool {
    metadata.is_some_and(|text| text.contains("\"test\":"))
}

pub fn preview_inferred_services(
    storage: &crate::state::storage::StorageManager,
    config: &crate::config::model::Config,
) -> Result<Vec<crate::impact::packet::Service>> {
    let mut services = collect_inferred_services(storage, &config.services.definitions)?;
    services.sort_by(|a, b| {
        a.name.cmp(&b.name).then_with(|| {
            a.directory
                .to_string_lossy()
                .cmp(&b.directory.to_string_lossy())
        })
    });
    Ok(services)
}

pub fn infer_services(indexer: &mut ProjectIndexer) -> Result<super::ServiceIndexStats> {
    let services =
        collect_inferred_services(&indexer.storage, &indexer.config.services.definitions)?;
    persist_service_assignments(indexer, &services)
}

fn persist_service_assignments(
    indexer: &mut ProjectIndexer,
    services: &[crate::impact::packet::Service],
) -> Result<super::ServiceIndexStats> {
    let mut files_assigned = 0;
    let conn_mut = indexer.storage.get_connection_mut();
    let tx = conn_mut.unchecked_transaction().into_diagnostic()?;
    tx.execute("UPDATE project_files SET service_name = NULL", [])
        .into_diagnostic()?;
    let mut sorted_services = services.to_vec();
    sorted_services.sort_by(|a, b| {
        b.directory
            .components()
            .count()
            .cmp(&a.directory.components().count())
    });
    for service in &sorted_services {
        let dir_str = service.directory.to_string_lossy().replace('\\', "/");
        let affected = if dir_str.is_empty() || dir_str == "." {
            tx.execute("UPDATE project_files SET service_name = ?1 WHERE file_path NOT LIKE '%/%' AND service_name IS NULL", rusqlite::params![service.name])
        } else {
            let pattern = format!("{dir_str}/%");
            tx.execute("UPDATE project_files SET service_name = ?1 WHERE (file_path LIKE ?2 OR file_path = ?3) AND service_name IS NULL", rusqlite::params![service.name, pattern, dir_str])
        }.into_diagnostic()?;
        files_assigned += affected;
    }
    tx.commit().into_diagnostic()?;
    Ok(super::ServiceIndexStats {
        services_inferred: services.len(),
        files_assigned,
    })
}

fn collect_inferred_services(
    storage: &crate::state::storage::StorageManager,
    declared: &[crate::config::model::ServiceDefinition],
) -> Result<Vec<crate::impact::packet::Service>> {
    use crate::coverage::services::{
        ApiRouteSource, DataModelSource, DirectoryTopology, infer_services,
    };
    use crate::impact::packet::{ApiRoute, DataModel};
    use crate::index::call_graph::CallGraph;
    let (routes, data_models) = {
        let conn = storage.get_connection();
        let mut route_stmt = conn.prepare(
            "SELECT ar.method, ar.path_pattern, ar.handler_symbol_name, ar.framework, ar.route_source, \
             ar.mount_prefix, ar.is_dynamic, ar.route_confidence, ar.evidence, \
             ar.auth_requirements, ar.schema_refs, ar.owning_service, ar.consumers, pf.file_path \
             FROM api_routes ar LEFT JOIN project_files pf ON ar.handler_file_id = pf.id",
        ).into_diagnostic()?;
        let routes: Vec<ApiRouteSource> = route_stmt
            .query_map([], |row| {
                let auth_raw: Option<String> = row.get(9)?;
                let schema_raw: Option<String> = row.get(10)?;
                let consumers_raw: Option<String> = row.get(12)?;

                let auth_requirements = auth_raw.and_then(|s| serde_json::from_str(&s).ok());
                let schema_refs = schema_raw.and_then(|s| serde_json::from_str(&s).ok());
                let consumers = consumers_raw.and_then(|s| serde_json::from_str(&s).ok());

                Ok(ApiRouteSource {
                    route: ApiRoute {
                        method: row.get(0)?,
                        path_pattern: row.get(1)?,
                        handler_symbol_name: row.get(2)?,
                        framework: row.get(3)?,
                        route_source: row.get(4)?,
                        mount_prefix: row.get(5)?,
                        is_dynamic: row.get::<_, i32>(6)? != 0,
                        route_confidence: row.get(7)?,
                        evidence: row.get(8)?,
                        auth_requirements,
                        schema_refs,
                        owning_service: row.get(11)?,
                        consumers,
                    },
                    registration_file_path: row.get(13)?,
                })
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;
        let mut dm_stmt = conn.prepare("SELECT dm.model_name, dm.model_kind, dm.confidence, dm.evidence, pf.file_path FROM data_models dm JOIN project_files pf ON dm.model_file_id = pf.id").into_diagnostic()?;
        let data_models: Vec<DataModelSource> = dm_stmt
            .query_map([], |row| {
                Ok(DataModelSource {
                    model: DataModel {
                        model_name: row.get(0)?,
                        model_kind: row.get(1)?,
                        confidence: row.get(2)?,
                        evidence: row.get(3)?,
                    },
                    source_path: row.get(4)?,
                })
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;
        (routes, data_models)
    };
    let call_graph = CallGraph {
        edges: super::extraction::get_all_call_edges_from_storage(storage)?,
    };

    let topology = DirectoryTopology {
        classifications: storage.get_directory_classifications().unwrap_or_default(),
    };
    Ok(infer_services(
        &routes,
        &data_models,
        &call_graph,
        &topology,
        declared,
    ))
}

/// Cozo `:put` must warn **and** return `Err` (Q1). Never swallow with `Ok(())`.
fn annotate_cozo_put<T>(result: Result<T>, context: &'static str) -> Result<T> {
    result.inspect_err(|err| {
        tracing::warn!(error = %err, "{context}");
    })
}

/// Parse a stored symbol kind for entrypoint classification.
/// Unknown kinds are skipped with a warning — never defaulted to Function (Q6).
fn symbol_kind_for_entrypoint(
    kind: &str,
    name: &str,
    file_path: &str,
) -> Option<crate::index::symbols::SymbolKind> {
    match crate::index::symbols::SymbolKind::parse(kind) {
        Some(parsed) => Some(parsed),
        None => {
            tracing::warn!(
                symbol = %name,
                kind = %kind,
                file = %file_path,
                "skipping symbol with unknown kind during entrypoint classification"
            );
            None
        }
    }
}

#[cfg(test)]
mod topology_unwrap_tests {
    use super::{annotate_cozo_put, resolve_service_for_path, symbol_kind_for_entrypoint};
    use crate::index::symbols::SymbolKind;

    #[test]
    fn topology_resolve_service_for_path_longest_prefix_wins() {
        let map = vec![
            ("src".to_string(), "root".to_string()),
            ("src/api".to_string(), "api".to_string()),
        ];
        assert_eq!(
            resolve_service_for_path("src/api/handler.rs", &map),
            Some("api".to_string())
        );
    }

    #[test]
    fn topology_unknown_symbol_kind_skipped_not_function() {
        assert_eq!(
            symbol_kind_for_entrypoint("NotARealKind", "mystery", "src/lib.rs"),
            None,
            "unknown kind must skip, not become Function"
        );
        assert_eq!(
            symbol_kind_for_entrypoint("Function", "main", "src/lib.rs"),
            Some(SymbolKind::Function)
        );
        assert_ne!(
            symbol_kind_for_entrypoint("NotARealKind", "mystery", "src/lib.rs"),
            Some(SymbolKind::Function)
        );
    }

    #[test]
    fn topology_cozo_put_error_propagates_not_ok() {
        let err = annotate_cozo_put::<()>(
            Err(miette::miette!("boom")),
            "partial KG failure: failed to put service_roots row",
        );
        assert!(err.is_err(), "Cozo put Err must not become Ok(())");
    }
}
