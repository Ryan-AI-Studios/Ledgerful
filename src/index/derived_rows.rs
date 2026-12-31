//! The tables that are built from source files after the index (0724):
//! `env_references`, `data_models`, `observability_patterns` and `api_routes`.
//!
//! Indexing a file again deletes its rows. Each table has a mark in
//! `index_metadata` that says that rows may be missing. Every delete sets the
//! marks; a writer that puts the rows of its files back removes the marks it
//! added. A whole-project extraction removes the mark of its table.

use crate::index::data_models::{ExtractedModel, is_in_generated_dir};
use crate::index::env_schema::{EnvReference, EnvSchemaExtractor};
use crate::index::observability::ObservedPattern;
use crate::index::routes::{FileRoutes, RouteExtractor, resolve_handler, route_row};
use crate::index::symbols::{Symbol, SymbolKind};
use crate::index::topology::{DirectoryRole, classify_by_path};
use crate::index::types::ProjectSymbol;
use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DerivedTable {
    EnvReferences,
    DataModels,
    Observability,
    ApiRoutes,
}

pub(crate) const ALL_TABLES: [DerivedTable; 4] = [
    DerivedTable::EnvReferences,
    DerivedTable::DataModels,
    DerivedTable::Observability,
    DerivedTable::ApiRoutes,
];

impl DerivedTable {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::EnvReferences => "env_references",
            Self::DataModels => "data_models",
            Self::Observability => "observability_patterns",
            Self::ApiRoutes => "api_routes",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::EnvReferences => "environment variable references",
            Self::DataModels => "data models",
            Self::Observability => "logging, error handling and telemetry",
            Self::ApiRoutes => "API routes",
        }
    }

    fn missing_key(self) -> String {
        format!("derived_rows_missing:{}", self.name())
    }

    /// Written by the first complete whole-project extraction of the table.
    /// An index without it was built before the marks and can have holes.
    fn tracked_key(self) -> String {
        format!("derived_rows_tracked:{}", self.name())
    }
}

fn put(conn: &Connection, key: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO main.index_metadata (key, value) VALUES (?1, '1')",
        [key],
    )
    .into_diagnostic()?;
    Ok(())
}

fn has(conn: &Connection, key: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.index_metadata WHERE key = ?1)",
        [key],
        |row| row.get(0),
    )
    .into_diagnostic()
}

/// Call it inside the transaction that deletes rows.
pub(crate) fn mark_all_missing(conn: &Connection) -> Result<()> {
    for table in ALL_TABLES {
        put(conn, &table.missing_key())?;
    }
    Ok(())
}

pub(crate) fn set_missing(conn: &Connection, table: DerivedTable) -> Result<()> {
    put(conn, &table.missing_key())
}

fn clear_mark(conn: &Connection, table: DerivedTable) -> Result<()> {
    conn.execute(
        "DELETE FROM main.index_metadata WHERE key = ?1",
        [table.missing_key()],
    )
    .into_diagnostic()?;
    Ok(())
}

/// For readers. An index run (`index_version`) by a version without the marks
/// left no tracked key. False when the index cannot tell.
pub(crate) fn are_missing(conn: &Connection, table: DerivedTable) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM index_metadata WHERE key = ?1) \
         OR (NOT EXISTS(SELECT 1 FROM index_metadata WHERE key = ?2) \
             AND EXISTS(SELECT 1 FROM index_metadata WHERE key = 'index_version') \
             AND EXISTS(SELECT 1 FROM project_files))",
        [table.missing_key(), table.tracked_key()],
        |row| row.get(0),
    )
    .unwrap_or(false)
}

/// Tracked and not marked. Unlike [`are_missing`] a failed read is an error.
pub(crate) fn is_current(conn: &Connection, table: DerivedTable) -> Result<bool> {
    Ok(has(conn, &table.tracked_key())? && !has(conn, &table.missing_key())?)
}

pub(crate) fn missing_names(conn: &Connection) -> Vec<&'static str> {
    ALL_TABLES
        .into_iter()
        .filter(|table| are_missing(conn, *table))
        .map(DerivedTable::name)
        .collect()
}

fn missing_labels(conn: &Connection, tables: &[DerivedTable]) -> Option<String> {
    let labels: Vec<&str> = tables
        .iter()
        .filter(|table| are_missing(conn, **table))
        .map(|table| table.label())
        .collect();
    (!labels.is_empty()).then(|| labels.join("; "))
}

/// The one line for a reader of `tables`, when rows of one of them may be
/// missing.
pub(crate) fn note(conn: &Connection, tables: &[DerivedTable]) -> Option<String> {
    missing_labels(conn, tables).map(|labels| {
        format!("The index may lack rows: {labels}. `ledgerful index --incremental` rebuilds them.")
    })
}

/// The sentence beside a risk level and the lists of changes.
pub(crate) fn risk_note(conn: &Connection) -> Option<String> {
    missing_labels(conn, &ALL_TABLES).map(|labels| {
        format!(
            "Risk reasons and changes may be missing because the index may lack rows: {labels}. \
             `ledgerful index --incremental` rebuilds them."
        )
    })
}

/// The write step of a whole-project extraction: replace the table in one
/// `IMMEDIATE` transaction. `generation` is the call graph generation read
/// before the first input. When another writer changed the index since, the
/// rows are old: the table stays as it is, is marked, and the answer is false.
pub(crate) fn replace_table(
    conn: &Connection,
    table: DerivedTable,
    generation: Option<&str>,
    write: impl FnOnce(&Transaction<'_>) -> Result<()>,
) -> Result<bool> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).into_diagnostic()?;
    let replaced = replace_table_on(&tx, table, generation, write)?;
    tx.commit().into_diagnostic()?;
    Ok(replaced)
}

/// [`replace_table`] inside an `IMMEDIATE` transaction of the caller.
pub(crate) fn replace_table_on(
    tx: &Transaction<'_>,
    table: DerivedTable,
    generation: Option<&str>,
    write: impl FnOnce(&Transaction<'_>) -> Result<()>,
) -> Result<bool> {
    let current = crate::index::call_graph::call_graph_generation(tx)?;
    let unchanged = current.as_deref() == generation;
    if unchanged {
        tx.execute(&format!("DELETE FROM {}", table.name()), [])
            .into_diagnostic()?;
        write(tx)?;
        clear_mark(tx, table)?;
        put(tx, &table.tracked_key())?;
    } else {
        warn!(
            "The index changed while {} was extracted; the table stays as it was",
            table.name()
        );
        set_missing(tx, table)?;
    }
    Ok(unchanged)
}

/// Languages that the data model, observability and route extractions read.
pub(crate) fn has_extractors(language: Option<&str>) -> bool {
    matches!(
        language,
        Some("Rust") | Some("TypeScript") | Some("JavaScript") | Some("Python") | Some("Go")
    )
}

/// A symbol as the extractors get it: name, kind and visibility only.
pub(crate) fn lean_symbol(name: &str, kind: SymbolKind, is_public: bool) -> Symbol {
    Symbol {
        name: name.to_string(),
        kind,
        is_public,
        cognitive_complexity: None,
        cyclomatic_complexity: None,
        line_start: None,
        line_end: None,
        qualified_name: None,
        byte_start: None,
        byte_end: None,
        entrypoint_kind: None,
        metadata: std::collections::BTreeMap::new(),
    }
}

/// The symbols of one parsed file as the database will hold them: one for each
/// qualified name and kind, the last one wins.
fn lean_symbols(symbols: &[ProjectSymbol]) -> Vec<Symbol> {
    let mut at: HashMap<(&str, &str), usize> = HashMap::new();
    let mut lean: Vec<Symbol> = Vec::new();
    for ps in symbols {
        let symbol = lean_symbol(
            &ps.symbol_name,
            crate::index::routes::parse_symbol_kind(&ps.symbol_kind),
            ps.is_public,
        );
        match at.entry((ps.qualified_name.as_str(), ps.symbol_kind.as_str())) {
            Entry::Occupied(entry) => lean[*entry.get()] = symbol,
            Entry::Vacant(entry) => {
                entry.insert(lean.len());
                lean.push(symbol);
            }
        }
    }
    lean
}

/// The rows that one file gives.
#[derive(Debug, Clone)]
pub(crate) struct FileRows {
    env: Vec<EnvReference>,
    /// `None`: the extractor failed.
    models: Option<Vec<ExtractedModel>>,
    /// `None`: the extractor failed.
    patterns: Option<Vec<ObservedPattern>>,
    /// `None`: the extractor failed.
    routes: Option<FileRoutes>,
}

impl FileRows {
    fn len(&self) -> usize {
        self.env.len()
            + self.models.as_ref().map_or(0, Vec::len)
            + self.patterns.as_ref().map_or(0, Vec::len)
            + self
                .routes
                .as_ref()
                .map_or(0, |found| found.routes.len() + found.mounts.len())
    }
}

/// `content` is the indexed text; `None` for a file that could not be read,
/// which has no rows.
pub(crate) fn derive_file_rows(
    path: &str,
    language: Option<&str>,
    content: Option<&str>,
    symbols: &[ProjectSymbol],
) -> FileRows {
    let mut rows = FileRows {
        env: Vec::new(),
        models: Some(Vec::new()),
        patterns: Some(Vec::new()),
        routes: Some(FileRoutes::default()),
    };
    let Some(content) = content else {
        return rows;
    };
    let file = Path::new(path);
    rows.env = EnvSchemaExtractor::extract_references_from_source(file, content);
    if !has_extractors(language) {
        return rows;
    }
    let symbols = lean_symbols(symbols);
    let models = crate::index::languages::extract_data_models(file, content, &symbols);
    rows.models = built_rows("Data model", path, models);
    let patterns = crate::index::observability::file_patterns(file, content);
    rows.patterns = built_rows("Observability", path, patterns);
    let routes = crate::index::languages::extract_file_routes(file, content, &symbols);
    rows.routes = built_rows("Route", path, routes);
    rows
}

/// `None` leaves the table marked as missing rows. A file that is nested too
/// deeply has none, now and after any other run.
fn built_rows<T: Default>(what: &str, path: &str, found: Result<T>) -> Option<T> {
    match found {
        Ok(rows) => Some(rows),
        Err(e) => {
            warn!("{what} extraction failed for {path}: {e}");
            crate::index::syntax_tree::is_too_deep(&e).then(T::default)
        }
    }
}

/// Above these, a run derives nothing and the marks stay: the commit hook has
/// one deadline and other writers wait 5 s at most. Measured on the Engine on
/// hosted Windows: post-commit took 3.2 s at 100 files and 9 s at 300.
/// Files to index again are counted and weighed; deleted files are not.
const MAX_FILES: usize = 100;
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Rows of one batch. Counted before the batch is written.
const MAX_ROWS: usize = 50_000;

/// Decide over the whole changed set, before the first write.
pub(crate) fn within_limit<'a>(paths: impl ExactSizeIterator<Item = &'a Path>) -> bool {
    paths.len() <= MAX_FILES
        && paths
            .map(|path| std::fs::metadata(path).map_or(0, |meta| meta.len()))
            .sum::<u64>()
            <= MAX_BYTES
}

/// What a writer put back for its files.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Built {
    env: bool,
    models: bool,
    patterns: bool,
    routes: bool,
}

impl Built {
    /// The batch only deleted files.
    pub(crate) const NOTHING_TO_BUILD: Self = Self {
        env: true,
        models: true,
        patterns: true,
        routes: true,
    };
    pub(crate) const NOT_BUILT: Self = Self {
        env: false,
        models: false,
        patterns: false,
        routes: false,
    };
}

/// Whether the rows of one batch are few enough to write. Asked before the
/// transaction, so that the write lock never covers a batch that is too large.
pub(crate) fn within_row_limit<'a>(files: impl IntoIterator<Item = &'a FileRows>) -> bool {
    let total: usize = files.into_iter().map(FileRows::len).sum();
    if total > MAX_ROWS {
        warn!("{total} derived rows in one batch are over the limit of {MAX_ROWS}; not written");
    }
    total <= MAX_ROWS
}

/// Insert the rows of the files of one batch, after their symbols.
pub(crate) fn write_rows(conn: &Connection, files: &[(i64, &str, &FileRows)]) -> Result<Built> {
    let now = chrono::Utc::now().to_rfc3339();
    let has_models = files
        .iter()
        .any(|(_, _, rows)| rows.models.as_ref().is_some_and(|m| !m.is_empty()));
    let roles = if has_models {
        directory_roles(conn)?
    } else {
        HashMap::new()
    };
    let generated: Vec<String> = roles
        .iter()
        .filter(|(_, role)| role.as_str() == "GENERATED")
        .map(|(dir, _)| dir.clone())
        .collect();

    // A project without any symbol has no routes (`RouteExtractor::extract`).
    let any_symbol: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM project_symbols)", [], |row| {
            row.get(0)
        })
        .into_diagnostic()?;

    let mut built = Built::NOTHING_TO_BUILD;
    for (file_id, path, rows) in files {
        for reference in &rows.env {
            crate::index::env_schema::insert_reference(conn, *file_id, reference, &now)?;
        }
        match &rows.models {
            Some(models) if !models.is_empty() => {
                if generated_can_differ(path, &roles) {
                    built.models = false;
                }
                let in_generated = is_in_generated_dir(path, &generated);
                for model in models {
                    crate::index::data_models::insert_model(
                        conn,
                        *file_id,
                        model,
                        in_generated,
                        &now,
                    )?;
                }
            }
            Some(_) => {}
            None => built.models = false,
        }
        match &rows.patterns {
            Some(patterns) => {
                crate::index::observability::insert_patterns(conn, *file_id, patterns, &now)?;
            }
            None => built.patterns = false,
        }
        match &rows.routes {
            Some(found) if any_symbol => {
                let routes = found
                    .routes
                    .iter()
                    .map(|route| route_row(conn, *file_id, route))
                    .collect::<Result<Vec<_>>>()?;
                RouteExtractor::insert_route_batch(conn, &routes)?;
                RouteExtractor::insert_mounts(conn, *file_id, &found.mounts)?;
            }
            Some(_) => {}
            None => built.routes = false,
        }
    }
    Ok(built)
}

fn directory_roles(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = conn
        .prepare("SELECT dir_path, role FROM project_topology")
        .into_diagnostic()?;
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .into_diagnostic()?
        .collect::<rusqlite::Result<_>>()
        .into_diagnostic()
}

/// A fresh index may see another set of generated directories than the stored
/// one: a directory above `path` is generated by its name, but has no such row,
/// or its content can decide its role.
fn generated_can_differ(path: &str, roles: &HashMap<String, String>) -> bool {
    path.match_indices('/').any(|(end, _)| {
        let dir = &path[..end];
        matches!(
            classify_by_path(dir),
            Some((DirectoryRole::Generated, confidence))
                if confidence < 0.8 || roles.get(dir).map(String::as_str) != Some("GENERATED")
        )
    })
}

/// What a writer reads inside its transaction before it deletes anything.
pub(crate) struct BeforeDelete {
    marked: Vec<DerivedTable>,
    route_rows: i64,
    /// Symbol names of the files, read only when there are routes.
    names: HashSet<String>,
}

/// Also lets go of the handlers that are about to be deleted, so that a route
/// of another file is not deleted with them; [`restore`] resolves it again.
pub(crate) fn before_delete(conn: &Connection, paths: &[&str]) -> Result<BeforeDelete> {
    let mut marked = Vec::new();
    for table in ALL_TABLES {
        if has(conn, &table.missing_key())? {
            marked.push(table);
        }
    }
    let route_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
        .into_diagnostic()?;
    let mut names = HashSet::new();
    if route_rows > 0 {
        let mut read = conn
            .prepare(
                "SELECT ps.symbol_name FROM project_symbols ps \
                 JOIN project_files pf ON ps.file_id = pf.id WHERE pf.file_path = ?1",
            )
            .into_diagnostic()?;
        let mut let_go = conn
            .prepare(
                "UPDATE api_routes SET handler_symbol_id = NULL WHERE handler_symbol_id IN \
                 (SELECT ps.id FROM project_symbols ps \
                  JOIN project_files pf ON ps.file_id = pf.id WHERE pf.file_path = ?1)",
            )
            .into_diagnostic()?;
        for path in paths {
            let found = read
                .query_map([path], |row| row.get::<_, String>(0))
                .into_diagnostic()?;
            for name in found {
                names.insert(name.into_diagnostic()?);
            }
            let_go.execute([path]).into_diagnostic()?;
        }
    }
    Ok(BeforeDelete {
        marked,
        route_rows,
        names,
    })
}

/// Call after the new rows of the batch are in: resolves the handlers again
/// that the batch can have changed, and removes the marks that the deletion
/// added, for the tables whose rows are all back. `new_names` are the names of
/// the symbols the writer inserted.
pub(crate) fn restore<'a>(
    conn: &Connection,
    before: &'a BeforeDelete,
    built: Built,
    new_names: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let mut routes_back = built.routes;
    // Without earlier routes, the batch resolved its own when it wrote them.
    if before.route_rows > 0 {
        let names: HashSet<&str> = before
            .names
            .iter()
            .map(String::as_str)
            .chain(new_names)
            .collect();
        resolve_again(conn, &names)?;
        // As a fresh index does, when the batch took the last symbol. The next
        // batch of the same run can bring symbols: the routes would be back
        // then, but their files are not read again. So the mark stays.
        let removed = conn
            .execute(
                "DELETE FROM api_routes WHERE NOT EXISTS (SELECT 1 FROM project_symbols)",
                [],
            )
            .into_diagnostic()?;
        conn.execute(
            "DELETE FROM route_mounts WHERE NOT EXISTS (SELECT 1 FROM project_symbols)",
            [],
        )
        .into_diagnostic()?;
        if removed > 0 {
            set_missing(conn, DerivedTable::ApiRoutes)?;
            routes_back = false;
        }
    }
    for (table, back) in [
        (DerivedTable::EnvReferences, built.env),
        (DerivedTable::DataModels, built.models),
        (DerivedTable::Observability, built.patterns),
        (DerivedTable::ApiRoutes, routes_back),
    ] {
        if back && !before.marked.contains(&table) {
            clear_mark(conn, table)?;
        }
    }
    Ok(())
}

/// A symbol of one of `names` came, went or moved: which one a route means can
/// differ now, in any file.
fn resolve_again(conn: &Connection, names: &HashSet<&str>) -> Result<()> {
    let mut stmt = conn
        .prepare(
            "SELECT id, handler_symbol_name, handler_file_id FROM api_routes \
             WHERE handler_symbol_name IS NOT NULL",
        )
        .into_diagnostic()?;
    let routes: Vec<(i64, String, i64)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .into_diagnostic()?
        .collect::<rusqlite::Result<_>>()
        .into_diagnostic()?;
    for (id, name, file_id) in routes {
        if names.contains(name.as_str()) {
            conn.execute(
                "UPDATE api_routes SET handler_symbol_id = ?1 WHERE id = ?2",
                rusqlite::params![resolve_handler(conn, &name, file_id)?, id],
            )
            .into_diagnostic()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::orchestrator::lifecycle::upsert_batch_with_rows;
    use crate::index::types::ProjectFile;
    use crate::state::migrations::get_migrations;
    use crate::state::storage::StorageManager;
    use std::path::PathBuf;

    fn storage() -> StorageManager {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        StorageManager::init_from_conn(conn)
    }

    fn file(path: &str) -> ProjectFile {
        ProjectFile {
            id: None,
            file_path: path.to_string(),
            language: Some("Rust".to_string()),
            content_hash: Some("h".to_string()),
            git_blob_oid: None,
            file_size: None,
            mtime_ns: None,
            parser_version: "1".to_string(),
            parse_status: "OK".to_string(),
            last_indexed_at: "now".to_string(),
        }
    }

    fn extracted(conn: &Connection) {
        for table in ALL_TABLES {
            let generation = crate::index::call_graph::call_graph_generation(conn).unwrap();
            assert!(replace_table(conn, table, generation.as_deref(), |_| Ok(())).unwrap());
        }
    }

    const CODE: &str = "pub fn load() { let _ = std::env::var(\"APP_TOKEN\"); }\n";

    #[test]
    fn an_index_without_tracked_keys_can_lack_rows_until_extraction() {
        let storage = storage();
        let conn = storage.get_connection();
        assert!(missing_names(conn).is_empty(), "nothing was indexed");
        conn.execute_batch(
            "INSERT INTO project_files (file_path, last_indexed_at) VALUES ('a.rs', 'now'); \
             INSERT INTO index_metadata (key, value) VALUES ('index_version', '1');",
        )
        .unwrap();
        assert_eq!(missing_names(conn).len(), 4);
        extracted(conn);
        assert!(missing_names(conn).is_empty());
    }

    #[test]
    fn an_index_change_during_an_extraction_keeps_the_table_and_marks_it() {
        let storage = storage();
        let conn = storage.get_connection();
        let before = crate::index::call_graph::call_graph_generation(conn).unwrap();
        crate::index::call_graph::invalidate_call_graph(conn).unwrap();
        extracted(conn);
        let written = replace_table(conn, DerivedTable::DataModels, before.as_deref(), |_| {
            panic!("old rows must not be written")
        })
        .unwrap();
        assert!(!written);
        assert!(are_missing(conn, DerivedTable::DataModels));
        assert!(!are_missing(conn, DerivedTable::EnvReferences));
    }

    #[test]
    fn a_batch_restores_only_the_marks_it_added_and_a_rollback_changes_nothing() {
        let mut storage = storage();
        extracted(storage.get_connection());
        let rows = |path: &str| vec![Some(derive_file_rows(path, Some("Rust"), Some(CODE), &[]))];
        upsert_batch_with_rows(
            &mut storage,
            &[file("a.rs")],
            &[vec![]],
            &[vec![]],
            &rows("a.rs"),
        )
        .unwrap();
        assert!(missing_names(storage.get_connection()).is_empty());

        set_missing(storage.get_connection(), DerivedTable::DataModels).unwrap();
        upsert_batch_with_rows(
            &mut storage,
            &[file("a.rs")],
            &[vec![]],
            &[vec![]],
            &rows("a.rs"),
        )
        .unwrap();
        assert_eq!(missing_names(storage.get_connection()), ["data_models"]);

        storage
            .get_connection()
            .execute_batch(
                "CREATE TRIGGER fail_env BEFORE INSERT ON env_references \
                 BEGIN SELECT RAISE(ABORT, 'no'); END;",
            )
            .unwrap();
        upsert_batch_with_rows(
            &mut storage,
            &[file("a.rs")],
            &[vec![]],
            &[vec![]],
            &rows("a.rs"),
        )
        .unwrap_err();
        let conn = storage.get_connection();
        assert_eq!(missing_names(conn), ["data_models"]);
        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM env_references", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kept, 1);
    }

    #[test]
    fn routes_removed_with_the_last_symbol_stay_marked() {
        let storage = storage();
        let conn = storage.get_connection();
        extracted(conn);
        conn.execute_batch(
            "INSERT INTO project_files (id, file_path, last_indexed_at) \
             VALUES (1, 'app.js', 'now'), (2, 'lib.js', 'now'); \
             INSERT INTO project_symbols \
             (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
             VALUES (2, 'help', 'help', 'Function', 'now'); \
             INSERT INTO api_routes \
             (method, path_pattern, handler_file_id, framework, last_indexed_at) \
             VALUES ('GET', '/health', 1, 'express', 'now');",
        )
        .unwrap();
        let routes = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
                .unwrap()
        };
        let run = || {
            let before = before_delete(conn, &["lib.js"]).unwrap();
            restore(conn, &before, Built::NOTHING_TO_BUILD, std::iter::empty()).unwrap();
        };

        run();
        assert_eq!(routes(), 1);
        assert!(missing_names(conn).is_empty());

        conn.execute("DELETE FROM project_symbols", []).unwrap();
        run();
        assert_eq!(routes(), 0);
        assert_eq!(missing_names(conn), ["api_routes"]);
    }

    #[test]
    fn a_run_above_a_limit_derives_nothing() {
        let path = PathBuf::from("no_such_file.rs");
        let many = vec![path.as_path(); MAX_FILES + 1];
        assert!(!within_limit(many.iter().copied()));
        assert!(within_limit(many.iter().take(MAX_FILES).copied()));

        let mut rows = derive_file_rows("a.rs", Some("Rust"), Some(CODE), &[]);
        rows.models = None;
        rows.patterns = None;
        rows.env = vec![rows.env[0].clone(); MAX_ROWS + 1];
        assert!(!within_row_limit([&rows]));
        rows.env.truncate(MAX_ROWS);
        assert!(within_row_limit([&rows]));
    }

    #[test]
    fn a_generated_name_needs_its_topology_row() {
        let mut roles = HashMap::new();
        assert!(!generated_can_differ("src/new/a.rs", &roles));
        assert!(generated_can_differ("src/__generated__/a.rs", &roles));
        roles.insert("src/__generated__".to_string(), "GENERATED".to_string());
        let (_, confidence) = classify_by_path("src/__generated__").unwrap();
        assert_eq!(
            generated_can_differ("src/__generated__/a.rs", &roles),
            confidence < 0.8
        );
    }
}
