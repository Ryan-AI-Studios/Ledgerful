use crate::index::derived_rows::{self, DerivedTable};
use crate::index::languages;
use crate::index::parallel_steps::{FileOutcome, extract_checked, map_in_order};
use crate::index::symbols::{Symbol, SymbolKind};
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{info, warn};

fn file_symbols_slice(map: &HashMap<i64, Vec<Symbol>>, file_id: i64) -> &[Symbol] {
    map.get(&file_id).map(Vec::as_slice).unwrap_or(&[])
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtractedRoute {
    pub method: String,
    pub path_pattern: String,
    pub handler_name: String,
    pub framework: String,
    pub route_source: String,
    pub mount_prefix: Option<String>,
    pub is_dynamic: bool,
    pub route_confidence: f64,
    pub evidence: String,
    #[serde(default)]
    pub auth_requirements: Option<Vec<String>>,
    #[serde(default)]
    pub schema_refs: Option<Vec<String>>,
    #[serde(default)]
    pub owning_service: Option<String>,
    #[serde(default)]
    pub consumers: Option<Vec<String>>,
    /// What is registered for the path, as written: handlers, middleware,
    /// decorators. A change of it, or of a function it names, is a change of
    /// the route (0732). Not stored.
    #[serde(skip)]
    pub arguments: Vec<String>,
    /// The layers and inline prefixes that the router expression puts on the
    /// route, as written. Not stored.
    #[serde(skip)]
    pub router_calls: Vec<String>,
    /// The name under which the outermost router of the route leaves its file:
    /// `default` or an exported name of a script, a module variable of Python.
    /// `None` when it does not, or when the prefix inside the file cannot be
    /// told. Then `mount_prefix` is the prefix of the file.
    #[serde(skip)]
    pub router: Option<String>,
}

/// A mount of a router of another file, as the file that mounts it says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedMount {
    /// The export name of the outermost router above the mount in this file.
    /// `None` for an app or a parameter that the file does not explain.
    pub parent: Option<String>,
    /// The module as written; for Python the module of `from a import b`.
    pub module: String,
    /// The imported name; `default` for a whole or default script import. For
    /// Python `orders.router` when `orders` is imported with `from`.
    pub name: String,
    /// The whole prefix inside this file from `parent` down to the mounted
    /// router. `None` when it cannot be told.
    pub prefix: Option<String>,
    /// Flask: `url_prefix` replaces the prefix of the blueprint.
    pub replaces: bool,
}

/// The routes and the mounts of other files that one file gives.
#[derive(Debug, Clone, Default)]
pub struct FileRoutes {
    pub routes: Vec<ExtractedRoute>,
    pub mounts: Vec<LinkedMount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteStats {
    pub total_routes: usize,
    pub frameworks_detected: Vec<String>,
    pub files_processed: usize,
    /// Source-language files skipped due to read or parse failure.
    /// Default-safe for older serialized consumers.
    #[serde(default)]
    pub files_skipped: usize,
    /// True when `files_skipped > 0` (inventory rebuild was suppressed).
    #[serde(default)]
    pub partial: bool,
}

pub struct RouteExtractor<'a> {
    storage: &'a StorageManager,
    repo_path: PathBuf,
    content_cache: Option<&'a HashMap<String, Arc<str>>>,
}

const ROUTE_BATCH_SIZE: usize = 500;

impl<'a> RouteExtractor<'a> {
    pub fn new(storage: &'a StorageManager, repo_path: PathBuf) -> Self {
        Self {
            storage,
            repo_path,
            content_cache: None,
        }
    }

    pub fn with_content_cache(mut self, cache: &'a HashMap<String, Arc<str>>) -> Self {
        self.content_cache = Some(cache);
        self
    }

    pub fn extract(&self) -> Result<RouteStats> {
        let conn = self.storage.get_connection();
        // Before the first input: see `derived_rows::replace_table`.
        let generation = crate::index::call_graph::call_graph_generation(conn)?;

        // 1. Query all project_files, in normalized path order (0619: row
        //    ids are not a semantic order).
        let mut file_stmt = conn
            .prepare(
                r"SELECT id, file_path, language, content_hash FROM project_files
                  WHERE parse_status != 'DELETED'
                  ORDER BY replace(file_path, '\', '/'), id",
            )
            .into_diagnostic()?;

        let mut file_rows: Vec<(i64, String, Option<String>, Option<String>)> = file_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;

        drop(file_stmt);

        // 2. Query all project_symbols, in the order they were extracted.
        //    Handlers are resolved by `resolve_handler`, not from this list.
        let mut sym_stmt = conn
            .prepare(
                "SELECT file_id, symbol_name, symbol_kind, is_public FROM project_symbols \
                 ORDER BY id",
            )
            .into_diagnostic()?;

        let symbol_rows: Vec<(i64, String, String, bool)> = sym_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i32>(3)? != 0,
                ))
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;

        drop(sym_stmt);

        // Full extract always rebuilds `api_routes` (clear-before-insert). Empty
        // symbols still DELETE so re-extract does not leave stale stacked rows.
        if symbol_rows.is_empty() {
            let replaced = derived_rows::replace_table(
                conn,
                DerivedTable::ApiRoutes,
                generation.as_deref(),
                |tx| {
                    tx.execute("DELETE FROM route_mounts", [])
                        .into_diagnostic()?;
                    Ok(())
                },
            )?;
            info!("No project symbols indexed; skipping route extraction.");
            return Ok(RouteStats {
                total_routes: 0,
                frameworks_detected: Vec::new(),
                files_processed: 0,
                files_skipped: 0,
                partial: !replaced,
            });
        }

        // 3. Build lookup maps
        // symbols_by_file: file_id -> Vec<Symbol>
        let mut symbols_by_file: HashMap<i64, Vec<Symbol>> = HashMap::new();

        for (file_id, name, kind, is_public) in &symbol_rows {
            let symbol = derived_rows::lean_symbol(name, parse_symbol_kind(kind), *is_public);
            symbols_by_file.entry(*file_id).or_default().push(symbol);
        }

        // 4. Walk source files and accumulate routes (no DB writes yet).
        let mut files_processed = 0usize;
        let mut files_skipped = 0usize;
        // A skipped file that a later run can read: the table cannot be replaced.
        let mut incomplete = false;
        let mut frameworks: HashSet<String> = HashSet::new();
        let mut all_routes: Vec<RouteRow> = Vec::new();
        let mut all_mounts: Vec<(i64, Vec<LinkedMount>)> = Vec::new();

        // Skip non-source language files
        file_rows.retain(|(_, _, language, _)| derived_rows::has_extractors(language.as_deref()));
        let content_cache = self.content_cache;
        let repo_path = self.repo_path.as_path();
        map_in_order(
            &file_rows,
            |(file_id, file_path, _, content_hash)| {
                extract_checked(
                    content_cache,
                    file_path,
                    content_hash.as_deref(),
                    repo_path,
                    |path, content| {
                        let file_symbols = file_symbols_slice(&symbols_by_file, *file_id);
                        languages::extract_file_routes(path, content, file_symbols)
                    },
                )
            },
            |(file_id, file_path, _, _), outcome| {
                match outcome {
                    FileOutcome::Extracted(found) => {
                        files_processed += 1;
                        for route in &found.routes {
                            frameworks.insert(route.framework.clone());
                            all_routes.push(route_row(conn, *file_id, route)?);
                        }
                        if !found.mounts.is_empty() {
                            all_mounts.push((*file_id, found.mounts));
                        }
                    }
                    FileOutcome::Changed => {
                        files_skipped += 1;
                        incomplete = true;
                        warn!(
                            path = %file_path,
                            "skipping route extract: file changed since it was indexed"
                        );
                    }
                    FileOutcome::Unreadable(e) => {
                        files_skipped += 1;
                        warn!(
                            path = %file_path,
                            error = %e,
                            "skipping route extract: file unreadable"
                        );
                    }
                    FileOutcome::Failed(e) => {
                        files_skipped += 1;
                        incomplete = true;
                        warn!(
                            path = %file_path,
                            error = %e,
                            "skipping route extract: parse failed"
                        );
                    }
                }
                Ok(())
            },
        )?;

        let mut frameworks_detected: Vec<String> = frameworks.into_iter().collect();
        frameworks_detected.sort();

        // Fail-safe inventory: a partial walk must not DELETE good rows.
        // 5. Atomic rebuild: one transaction DELETE + batched inserts. A crash
        //    mid-tx rolls back to the pre-extract state.
        let total_routes = all_routes.len();
        let replaced = if incomplete {
            derived_rows::set_missing(conn, DerivedTable::ApiRoutes)?;
            false
        } else {
            derived_rows::replace_table(
                conn,
                DerivedTable::ApiRoutes,
                generation.as_deref(),
                |tx| {
                    for chunk in all_routes.chunks(ROUTE_BATCH_SIZE) {
                        Self::insert_route_batch(tx, chunk)?;
                    }
                    tx.execute("DELETE FROM route_mounts", [])
                        .into_diagnostic()?;
                    for (file_id, mounts) in &all_mounts {
                        Self::insert_mounts(tx, *file_id, mounts)?;
                    }
                    crate::index::route_prefixes::compose(tx)
                },
            )?
        };
        // Leave `api_routes` untouched and report existing count + skip honesty.
        if !replaced {
            let existing_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
                .into_diagnostic()?;
            warn!(
                files_skipped,
                files_processed,
                existing_routes = existing_count,
                "route extract partial: leaving api_routes untouched (no atomic rebuild)"
            );
            return Ok(RouteStats {
                total_routes: existing_count as usize,
                frameworks_detected,
                files_processed,
                files_skipped,
                partial: true,
            });
        }

        info!(
            "Route extraction complete: {} routes from {} files, frameworks: {:?}",
            total_routes, files_processed, frameworks_detected
        );

        Ok(RouteStats {
            total_routes,
            frameworks_detected,
            files_processed,
            files_skipped,
            partial: false,
        })
    }

    /// Insert a batch of routes on an open transaction (no commit).
    pub(crate) fn insert_route_batch(tx: &Connection, routes: &[RouteRow]) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();

        for route in routes {
            let auth_reqs = serde_json::to_string(&route.auth_requirements)
                .unwrap_or_else(|_| "[]".to_string());
            let schema_refs =
                serde_json::to_string(&route.schema_refs).unwrap_or_else(|_| "[]".to_string());
            let consumers =
                serde_json::to_string(&route.consumers).unwrap_or_else(|_| "[]".to_string());

            tx.execute(
                "INSERT INTO api_routes \
                 (method, path_pattern, handler_symbol_id, handler_symbol_name, handler_file_id, \
                  framework, route_source, mount_prefix, is_dynamic, route_confidence, evidence, \
                  auth_requirements, schema_refs, owning_service, consumers, last_indexed_at, \
                  own_prefix, router) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                         ?8, ?17)",
                rusqlite::params![
                    route.method,
                    route.path_pattern,
                    route.handler_symbol_id,
                    route.handler_symbol_name,
                    route.handler_file_id,
                    route.framework,
                    route.route_source,
                    route.mount_prefix,
                    route.is_dynamic as i32,
                    route.route_confidence,
                    route.evidence,
                    auth_reqs,
                    schema_refs,
                    route.owning_service,
                    consumers,
                    now,
                    route.router,
                ],
            )
            .into_diagnostic()?;
        }

        Ok(())
    }

    /// Insert the mounts of one file on an open transaction (no commit).
    pub(crate) fn insert_mounts(
        tx: &Connection,
        file_id: i64,
        mounts: &[LinkedMount],
    ) -> Result<()> {
        for mount in mounts {
            tx.prepare_cached(
                "INSERT INTO route_mounts (file_id, parent, module, name, prefix, replaces) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .into_diagnostic()?
            .execute(rusqlite::params![
                file_id,
                mount.parent,
                mount.module,
                mount.name,
                mount.prefix,
                mount.replaces as i32,
            ])
            .into_diagnostic()?;
        }
        Ok(())
    }

    /// Delete routes belonging to specific file IDs, for incremental re-indexing.
    pub fn clear_routes(&self, file_ids: &[i64]) -> Result<()> {
        if file_ids.is_empty() {
            return Ok(());
        }

        let conn = self.storage.get_connection();
        for &fid in file_ids {
            conn.execute("DELETE FROM api_routes WHERE handler_file_id = ?1", [fid])
                .into_diagnostic()?;
            conn.execute("DELETE FROM route_mounts WHERE file_id = ?1", [fid])
                .into_diagnostic()?;
        }
        Ok(())
    }
}

/// Internal struct for accumulating route rows before batch insert.
pub(crate) struct RouteRow {
    method: String,
    path_pattern: String,
    handler_symbol_id: Option<i64>,
    handler_symbol_name: Option<String>,
    handler_file_id: i64,
    framework: String,
    route_source: String,
    mount_prefix: Option<String>,
    is_dynamic: bool,
    route_confidence: f64,
    evidence: Option<String>,
    auth_requirements: Option<Vec<String>>,
    schema_refs: Option<Vec<String>>,
    owning_service: Option<String>,
    consumers: Option<Vec<String>>,
    router: Option<String>,
}

/// The symbol that the handler `name` of a route means: one in the file that
/// registers the route, else the first one of the project. The order is total
/// and semantic (0619: path, then earliest known span, then qualified name);
/// the row id breaks only rows identical in every semantic column.
pub(crate) fn resolve_handler(
    conn: &Connection,
    name: &str,
    registration_file_id: i64,
) -> Result<Option<i64>> {
    conn.prepare_cached(
        r"SELECT ps.id FROM project_symbols ps
          LEFT JOIN project_files pf ON pf.id = ps.file_id
          WHERE ps.symbol_name = ?1
          ORDER BY (ps.file_id <> ?2), (instr(ps.qualified_name, '::') > 0),
                   (pf.file_path IS NULL), replace(pf.file_path, '\', '/'),
                   (ps.line_start IS NULL), ps.line_start,
                   (ps.byte_start IS NULL), ps.byte_start,
                   ps.qualified_name, ps.symbol_kind,
                   (ps.signature_hash IS NULL), ps.signature_hash, ps.id
          LIMIT 1",
    )
    .into_diagnostic()?
    .query_row(rusqlite::params![name, registration_file_id], |row| {
        row.get(0)
    })
    .optional()
    .into_diagnostic()
}

/// The row of one route that the file `file_id` registers.
pub(crate) fn route_row(
    conn: &Connection,
    file_id: i64,
    route: &ExtractedRoute,
) -> Result<RouteRow> {
    Ok(RouteRow {
        method: route.method.clone(),
        path_pattern: route.path_pattern.clone(),
        handler_symbol_id: resolve_handler(conn, &route.handler_name, file_id)?,
        handler_symbol_name: Some(route.handler_name.clone()),
        handler_file_id: file_id,
        framework: route.framework.clone(),
        route_source: route.route_source.clone(),
        mount_prefix: route.mount_prefix.clone(),
        is_dynamic: route.is_dynamic,
        route_confidence: route.route_confidence,
        evidence: Some(route.evidence.clone()),
        auth_requirements: route.auth_requirements.clone(),
        schema_refs: route.schema_refs.clone(),
        owning_service: route.owning_service.clone(),
        consumers: route.consumers.clone(),
        router: route.router.clone(),
    })
}

/// Helper: parse a symbol_kind string from the DB into a SymbolKind enum.
pub(crate) fn parse_symbol_kind(kind: &str) -> SymbolKind {
    match kind {
        "Function" => SymbolKind::Function,
        "Method" => SymbolKind::Method,
        "Class" => SymbolKind::Class,
        "Struct" => SymbolKind::Struct,
        "Enum" => SymbolKind::Enum,
        "Trait" => SymbolKind::Trait,
        "Interface" => SymbolKind::Interface,
        "Type" => SymbolKind::Type,
        "Variable" => SymbolKind::Variable,
        "Constant" => SymbolKind::Constant,
        "Module" => SymbolKind::Module,
        _ => SymbolKind::Function,
    }
}

// --- Tests ---

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::migrations::get_migrations;
    use rusqlite::Connection;

    fn in_memory_storage() -> StorageManager {
        let conn = Connection::open_in_memory().unwrap();
        let mut conn = conn;
        get_migrations().to_latest(&mut conn).unwrap();
        StorageManager::init_from_conn(conn)
    }

    #[test]
    fn test_route_stats_serialization() {
        let stats = RouteStats {
            total_routes: 5,
            frameworks_detected: vec!["Axum".to_string(), "Express".to_string()],
            files_processed: 3,
            files_skipped: 0,
            partial: false,
        };
        let json = serde_json::to_string(&stats).unwrap();
        assert!(json.contains("total_routes"));
        assert!(json.contains("frameworks_detected"));
        assert!(json.contains("files_processed"));
        assert!(json.contains("files_skipped"));
        assert!(json.contains("partial"));

        // Older payloads without the new fields still deserialize (serde default).
        let legacy = r#"{"total_routes":1,"frameworks_detected":[],"files_processed":0}"#;
        let decoded: RouteStats = serde_json::from_str(legacy).unwrap();
        assert_eq!(decoded.files_skipped, 0);
        assert!(!decoded.partial);
    }

    #[test]
    fn file_symbols_slice_lookup_is_populated_not_empty() {
        let mut map = HashMap::new();
        map.insert(
            7,
            vec![Symbol {
                name: "handler".to_string(),
                kind: SymbolKind::Function,
                is_public: true,
                cognitive_complexity: None,
                cyclomatic_complexity: None,
                line_start: None,
                line_end: None,
                qualified_name: None,
                byte_start: None,
                byte_end: None,
                entrypoint_kind: None,
                metadata: Default::default(),
            }],
        );
        let slice = file_symbols_slice(&map, 7);
        assert_eq!(slice.len(), 1);
        assert_eq!(slice[0].name, "handler");
        assert!(file_symbols_slice(&map, 99).is_empty());
    }

    #[test]
    fn test_extracted_route_equality() {
        let r1 = ExtractedRoute {
            method: "GET".to_string(),
            path_pattern: "/users".to_string(),
            handler_name: "get_users".to_string(),
            framework: "Axum".to_string(),
            route_source: "DECORATOR".to_string(),
            mount_prefix: None,
            is_dynamic: false,
            route_confidence: 1.0,
            evidence: "test".to_string(),
            auth_requirements: None,
            schema_refs: None,
            owning_service: None,
            consumers: None,
            arguments: Vec::new(),
            router_calls: Vec::new(),
            router: None,
        };
        let r2 = r1.clone();
        assert_eq!(r1, r2);
    }

    #[test]
    fn test_route_extractor_empty_symbols() {
        let storage = in_memory_storage();
        let extractor = RouteExtractor::new(&storage, PathBuf::from("/tmp/test_repo"));

        let stats = extractor.extract().unwrap();
        assert_eq!(stats.total_routes, 0);
        assert_eq!(stats.files_processed, 0);
        assert_eq!(stats.files_skipped, 0);
        assert!(!stats.partial);
        assert!(stats.frameworks_detected.is_empty());
    }

    /// Partial walk (unreadable source file) must not wipe existing `api_routes`.
    #[test]
    fn test_extract_skips_do_not_wipe_existing_routes() {
        let storage = in_memory_storage();
        let conn = storage.get_connection();

        // project_file points at a path that does not exist on disk.
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                "src/missing_routes.rs",
                "Rust",
                "hash_missing",
                100,
                "2026-05-01T00:00:00Z",
            ),
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();

        // Symbols present so we do not take the empty-symbols early DELETE path.
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                file_id,
                "crate::keep_handler",
                "keep_handler",
                "Function",
                "2026-05-01T00:00:00Z",
            ),
        )
        .unwrap();

        conn.execute(
            "INSERT INTO api_routes
                (method, path_pattern, handler_symbol_name, handler_file_id,
                 framework, route_source, is_dynamic, route_confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                "GET",
                "/keep",
                "keep_handler",
                file_id,
                "Axum",
                "DECORATOR",
                0,
                1.0,
                "2026-05-01T00:00:00Z",
            ],
        )
        .unwrap();

        let before: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(before, 1);

        // Repo root has no source files → read fails → files_skipped > 0.
        let extractor = RouteExtractor::new(&storage, PathBuf::from("/tmp/ledgerful_no_such_repo"));
        let stats = extractor.extract().unwrap();
        assert!(
            stats.files_skipped > 0,
            "missing on-disk file must count as skip"
        );
        assert!(stats.partial);
        assert_eq!(
            stats.total_routes, before as usize,
            "total_routes should report existing table count"
        );

        let after: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            after, before,
            "partial extract must leave api_routes untouched"
        );

        let kept_path: String = conn
            .query_row(
                "SELECT path_pattern FROM api_routes WHERE path_pattern = '/keep'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept_path, "/keep");
    }

    /// Empty-symbol extract must DELETE prior rows (no stale stacks left behind).
    #[test]
    fn test_extract_empty_symbols_clears_stale_routes() {
        let storage = in_memory_storage();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            ("src/routes.rs", "Rust", "hash1", 100, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO api_routes
                (method, path_pattern, handler_symbol_name, handler_file_id,
                 framework, route_source, is_dynamic, route_confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                "GET",
                "/stale",
                "stale_handler",
                file_id,
                "Axum",
                "DECORATOR",
                0,
                1.0,
                "2026-05-01T00:00:00Z",
            ],
        )
        .unwrap();

        let before: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(before, 1);

        // No project_symbols → early path still clears api_routes.
        let extractor = RouteExtractor::new(&storage, PathBuf::from("/tmp/test_repo"));
        let stats = extractor.extract().unwrap();
        assert_eq!(stats.total_routes, 0);

        let after: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(after, 0);
    }

    #[test]
    fn test_clear_routes_by_file_ids() {
        let storage = in_memory_storage();

        let conn = storage.get_connection();

        // Insert a project_file
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            ("src/routes.rs", "Rust", "hash1", 100, "2026-05-01T00:00:00Z"),
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        // Insert a symbol for the handler
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (file_id, "crate::get_users", "get_users", "Function", "2026-05-01T00:00:00Z"),
        ).unwrap();
        let symbol_id = conn.last_insert_rowid();

        // Insert a route
        conn.execute(
            "INSERT INTO api_routes
                (method, path_pattern, handler_symbol_id, handler_symbol_name, handler_file_id,
                 framework, route_source, is_dynamic, route_confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                "GET",
                "/users",
                symbol_id,
                "get_users",
                file_id,
                "Axum",
                "DECORATOR",
                0,
                1.0,
                "2026-05-01T00:00:00Z",
            ],
        )
        .unwrap();

        // Verify route exists
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);

        // Clear routes for the file
        let extractor = RouteExtractor::new(&storage, PathBuf::from("/tmp/test_repo"));
        extractor.clear_routes(&[file_id]).unwrap();

        // Verify route was deleted
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn test_clear_routes_empty_ids() {
        let storage = in_memory_storage();
        let extractor = RouteExtractor::new(&storage, PathBuf::from("/tmp/test_repo"));
        // Should be a no-op
        extractor.clear_routes(&[]).unwrap();
    }

    #[test]
    fn test_parse_symbol_kind_routes() {
        assert_eq!(parse_symbol_kind("Function"), SymbolKind::Function);
        assert_eq!(parse_symbol_kind("Method"), SymbolKind::Method);
        assert_eq!(parse_symbol_kind("Class"), SymbolKind::Class);
        assert_eq!(parse_symbol_kind("Unknown"), SymbolKind::Function);
    }

    /// E2E test: RouteExtractor with a real Rust project file that has routes.
    #[test]
    fn test_full_pipeline_rust_route_extraction() {
        use std::fs;

        // 1. Create a temporary directory with an Axum-style Rust file
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let src_dir = dir.path().join("src");
        fs::create_dir_all(&src_dir).expect("failed to create src dir");

        let routes_content = r#"use axum::Router;
use axum::routing::get;

async fn get_users() {}
async fn create_user() {}

fn app() -> Router {
    Router::new()
        .route("/users", get(get_users))
        .route("/users", axum::routing::post(create_user))
}
"#;
        let routes_path = src_dir.join("routes.rs");
        fs::write(&routes_path, routes_content).expect("failed to write routes.rs");

        // 2. Create an in-memory DB with migrations applied
        let storage = in_memory_storage();

        // 3. Insert project_files and project_symbols entries
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            ("src/routes.rs", "Rust", blake3::hash(routes_content.as_bytes()).to_hex().to_string(), 200, "2026-05-01T00:00:00Z"),
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        for (qualified, name) in [
            ("crate::get_users", "get_users"),
            ("crate::create_user", "create_user"),
        ] {
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (file_id, qualified, name, "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
            ).unwrap();
        }

        // 4. Run RouteExtractor::extract()
        let extractor = RouteExtractor::new(&storage, dir.path().to_path_buf());
        let stats = extractor.extract().expect("route extraction failed");

        // 5. Verify stats
        assert!(
            stats.files_processed >= 1,
            "expected at least 1 file processed"
        );
        assert!(
            stats.total_routes >= 1,
            "expected at least 1 route extracted"
        );

        // 6. Verify api_routes table has entries
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert!(
            count >= 1,
            "expected at least 1 route in api_routes table, got {}",
            count
        );
    }

    type RouteFixtureFile = (&'static str, &'static str, Vec<(&'static str, Option<i32>)>);

    /// 0619: files and symbols for the route tie fixtures. Each symbol is
    /// `(qualified_name, line_start)`; the simple name is the last `::` part.
    fn route_tie_fixture() -> Vec<RouteFixtureFile> {
        let main = "use axum::Router;\nuse axum::routing::get;\n\nfn app() -> Router {\n    Router::new().route(\"/users\", get(list_users))\n}\n";
        let handlers = "use axum::Router;\nuse axum::routing::get;\n\npub async fn get_user() {}\n\nfn app() -> Router {\n    Router::new().route(\"/users/{id}\", get(get_user))\n}\n";
        let plain = "pub async fn placeholder() {}\n";
        vec![
            ("a/api.rs", plain, vec![("a::list_users", Some(1))]),
            ("a/other.rs", plain, vec![("a::get_user", Some(1))]),
            ("b/api.rs", plain, vec![("b::list_users", Some(1))]),
            (
                "c/handlers.rs",
                handlers,
                vec![
                    ("c::get_user", Some(10)),
                    ("c::v1::get_user", Some(30)),
                    ("c::legacy::get_user", None),
                ],
            ),
            ("routes/main.rs", main, vec![]),
        ]
    }

    /// Seeds the fixture into a fresh DB (files, then symbols) in forward or
    /// fully reversed insert order, runs `extract()`, and returns each
    /// persisted route's handler as `(path_pattern, file_path, qualified_name,
    /// line_start)` through the `api_routes → project_symbols → project_files`
    /// join. Ids are never compared.
    type ResolvedRoute = (String, Option<String>, Option<String>, Option<i32>);

    fn resolved_routes(reverse: bool) -> Vec<ResolvedRoute> {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let mut files = route_tie_fixture();
        for (path, content, _) in &files {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, content).unwrap();
        }
        let storage = in_memory_storage();
        let conn = storage.get_connection();
        let mut symbols: Vec<(&str, &str, Option<i32>)> = files
            .iter()
            .flat_map(|(path, _, syms)| syms.iter().map(move |(q, l)| (*path, *q, *l)))
            .collect();
        if reverse {
            files.reverse();
            symbols.reverse();
        }
        let mut ids = HashMap::new();
        for (path, content, _) in &files {
            conn.execute(
                "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
                 VALUES (?1, 'Rust', ?2, 1, 'now')",
                rusqlite::params![path, blake3::hash(content.as_bytes()).to_hex().to_string()],
            )
            .unwrap();
            ids.insert(*path, conn.last_insert_rowid());
        }
        for (path, qualified, line) in symbols {
            let name = qualified.rsplit("::").next().unwrap();
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at, line_start, byte_start)
                 VALUES (?1, ?2, ?3, 'Function', 1, 1.0, 'now', ?4, ?5)",
                rusqlite::params![ids[path], qualified, name, line, line.map(|l| l * 10)],
            )
            .unwrap();
        }
        RouteExtractor::new(&storage, dir.path().to_path_buf())
            .extract()
            .expect("extract");
        let mut stmt = conn
            .prepare(
                "SELECT r.path_pattern, pf.file_path, ps.qualified_name, ps.line_start
                 FROM api_routes r
                 LEFT JOIN project_symbols ps ON ps.id = r.handler_symbol_id
                 LEFT JOIN project_files pf ON pf.id = ps.file_id
                 ORDER BY r.path_pattern",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// 0619 DoD-6 (RED on base): handler resolution must not depend on row
    /// ids. Fallback picks the path-first file; the same-file preference picks
    /// that file's earliest known span, never the NULL-span row.
    #[test]
    fn route_handler_ties_resolve_by_path_and_span_not_row_order() {
        let forward = resolved_routes(false);
        let reverse = resolved_routes(true);
        assert_eq!(
            forward, reverse,
            "reversed insert order must not change handler resolution"
        );
        let expected = vec![
            (
                "/users".to_string(),
                Some("a/api.rs".to_string()),
                Some("a::list_users".to_string()),
                Some(1),
            ),
            (
                "/users/{id}".to_string(),
                Some("c/handlers.rs".to_string()),
                Some("c::get_user".to_string()),
                Some(10),
            ),
        ];
        assert_eq!(
            forward, expected,
            "fallback and same-file + span resolution"
        );
    }

    /// Re-extract must rebuild, not stack: two consecutive extract() → stable COUNT.
    #[test]
    fn test_extract_twice_does_not_stack_routes() {
        use std::fs;

        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let src_dir = dir.path().join("src");
        fs::create_dir_all(&src_dir).expect("failed to create src dir");

        let routes_content = r#"use axum::Router;
use axum::routing::get;

async fn get_users() {}
async fn create_user() {}

fn app() -> Router {
    Router::new()
        .route("/users", get(get_users))
        .route("/users", axum::routing::post(create_user))
}
"#;
        let routes_path = src_dir.join("routes.rs");
        fs::write(&routes_path, routes_content).expect("failed to write routes.rs");

        let storage = in_memory_storage();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            ("src/routes.rs", "Rust", blake3::hash(routes_content.as_bytes()).to_hex().to_string(), 200, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();

        for (qualified, name) in [
            ("crate::get_users", "get_users"),
            ("crate::create_user", "create_user"),
        ] {
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (file_id, qualified, name, "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
            )
            .unwrap();
        }

        let extractor = RouteExtractor::new(&storage, dir.path().to_path_buf());
        let stats1 = extractor.extract().expect("first extract failed");
        assert!(
            stats1.total_routes >= 1,
            "expected at least 1 route on first extract"
        );

        let count_after_first: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            count_after_first as usize, stats1.total_routes,
            "first extract COUNT should match stats"
        );

        let stats2 = extractor.extract().expect("second extract failed");
        let count_after_second: i64 = conn
            .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
            .unwrap();

        assert_eq!(
            stats2.total_routes, stats1.total_routes,
            "second extract must not stack routes (stats)"
        );
        assert_eq!(
            count_after_second, count_after_first,
            "second extract must not stack routes (COUNT); got {} then {}",
            count_after_first, count_after_second
        );
        // Explicit non-2× guard (regression for append-only bug)
        assert_ne!(
            count_after_second,
            count_after_first * 2,
            "COUNT must not double on re-extract"
        );
    }
}
