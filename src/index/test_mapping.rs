use crate::index::call_graph::call_graph_generation;
use crate::index::content_cache::load_indexed_source;
use crate::index::resolve::{Family, META_CALL_MODULE, file_family};
use crate::index::symbols::META_IN_TESTS;
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tracing::{info, warn};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TestMappingStats {
    pub total_mappings: usize,
    pub import_mappings: usize,
    pub naming_convention_mappings: usize,
    pub same_file_mappings: usize,
    pub coverage_mappings: usize,
    pub files_processed: usize,
}

struct TestMappingRow {
    test_symbol_id: Option<i64>,
    test_file_id: i64,
    tested_symbol_id: Option<i64>,
    tested_file_id: Option<i64>,
    confidence: f64,
    mapping_kind: String,
    evidence: Option<String>,
}

struct IndexedFunction {
    id: i64,
    name: String,
    file_id: i64,
    path: String,
    language: Option<String>,
    metadata: Option<String>,
    /// Of the whole file.
    content_hash: Option<String>,
}

impl IndexedFunction {
    fn is_test(&self) -> bool {
        is_test_function(&self.name, &self.path, self.language.as_deref()) || self.is_marked_test()
    }

    /// The inline modules around it that are not for tests, one in each line.
    fn modules(&self) -> Option<String> {
        let metadata = self.metadata.as_deref()?;
        if !metadata.contains(META_CALL_MODULE) {
            return None;
        }
        let mut facts: HashMap<String, String> = serde_json::from_str(metadata).ok()?;
        if facts.contains_key(META_IN_TESTS) {
            return None;
        }
        facts.remove(META_CALL_MODULE)
    }

    /// The parser saw a test attribute on it.
    fn is_marked_test(&self) -> bool {
        metadata_marks_test(self.metadata.as_deref())
    }
}

/// A function that a test can be about.
struct Candidate {
    id: i64,
    file_id: i64,
    /// See [`IndexedFunction::modules`].
    modules: Option<String>,
}

/// Of the functions `candidates` of one name, those that an import from `modules`
/// can mean: when a file has several, the one in the inline module that the
/// import names, else the one outside them.
fn imported_from<'c>(candidates: &'c [Candidate], modules: &[String]) -> Vec<&'c Candidate> {
    let lines = |c: &'c Candidate| c.modules.as_deref().unwrap_or("").split('\n');
    let named = |c: &'c Candidate| {
        lines(c).any(|around| {
            let last = around.rsplit("::").next();
            modules.iter().any(|module| last == Some(module.as_str()))
        })
    };
    let outside = |c: &'c Candidate| lines(c).any(str::is_empty);
    let files_of = |fits: &dyn Fn(&'c Candidate) -> bool| -> HashSet<i64> {
        let fitting = candidates.iter().filter(|&c| fits(c));
        fitting.map(|c| c.file_id).collect()
    };
    let (with_named, with_outside) = (files_of(&named), files_of(&outside));
    candidates
        .iter()
        .filter(|&c| {
            if with_named.contains(&c.file_id) {
                named(c)
            } else {
                !with_outside.contains(&c.file_id) || outside(c)
            }
        })
        .collect()
}

pub struct TestMapper<'a> {
    storage: &'a StorageManager,
    repo_path: PathBuf,
    content_cache: Option<&'a HashMap<String, Arc<str>>>,
}

impl<'a> TestMapper<'a> {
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

    /// Replace all links. The old ones stay when the build fails or when another
    /// writer changes the index twice while it runs.
    pub fn extract(&self) -> Result<TestMappingStats> {
        for _ in 0..2 {
            if let Some(stats) = self.try_extract()? {
                return Ok(stats);
            }
        }
        warn!(target: "cli_summary", "The index changed while the links to tests were built; the old links stay.");
        Ok(TestMappingStats::default())
    }

    /// `None` when another writer changed the index meanwhile.
    fn try_extract(&self) -> Result<Option<TestMappingStats>> {
        let conn = self.storage.get_connection();
        let started = Instant::now();
        // Before the symbols are read.
        let generation = call_graph_generation(conn)?;

        // 1. Query all function symbols (test-set SELECT includes metadata).
        let mut test_stmt = conn
            .prepare(
                "SELECT ps.id, ps.symbol_name, ps.file_id, pf.file_path, pf.language, ps.metadata,
                        pf.content_hash
                 FROM project_symbols ps
                 JOIN project_files pf ON ps.file_id = pf.id
                 WHERE ps.symbol_kind = 'Function'
                 AND pf.parse_status != 'DELETED'",
            )
            .into_diagnostic()?;

        let all_function_rows: Vec<IndexedFunction> = test_stmt
            .query_map([], |row| {
                Ok(IndexedFunction {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    file_id: row.get(2)?,
                    path: row.get(3)?,
                    language: row.get(4)?,
                    metadata: row.get(5)?,
                    content_hash: row.get(6)?,
                })
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;

        drop(test_stmt);

        // In a file with marked tests, the other functions are helpers.
        let files_with_marked_tests: std::collections::HashSet<i64> = all_function_rows
            .iter()
            .filter(|f| f.is_marked_test())
            .map(|f| f.file_id)
            .collect();
        let test_functions: Vec<&IndexedFunction> = all_function_rows
            .iter()
            .filter(|f| f.is_test())
            .filter(|f| f.is_marked_test() || !files_with_marked_tests.contains(&f.file_id))
            .collect();

        let families: HashMap<i64, Option<Family>> = all_function_rows
            .iter()
            .map(|f| (f.file_id, file_family(&f.path)))
            .collect();
        let family = |file_id: i64| families.get(&file_id).copied().flatten();

        let mut functions_by_file: HashMap<i64, Vec<&IndexedFunction>> = HashMap::new();
        for f in &all_function_rows {
            functions_by_file.entry(f.file_id).or_default().push(f);
        }

        // 3. Build lookup (narrow SELECT — no metadata).
        let mut symbol_lookup: HashMap<String, Vec<Candidate>> = HashMap::new();
        let mut sym_stmt = conn
            .prepare(
                "SELECT ps.id, ps.symbol_name, ps.file_id, ps.qualified_name
                 FROM project_symbols ps
                 JOIN project_files pf ON ps.file_id = pf.id
                 WHERE ps.symbol_kind = 'Function'
                 AND pf.parse_status != 'DELETED'",
            )
            .into_diagnostic()?;

        let symbol_rows: Vec<(i64, String, i64, String)> = sym_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;

        drop(sym_stmt);

        let by_id: HashMap<i64, &IndexedFunction> =
            all_function_rows.iter().map(|f| (f.id, f)).collect();
        for (id, name, file_id, qualified_name) in &symbol_rows {
            // `one::help` cannot be imported, nor is it what a test is named after,
            // when `one` is a function; `small::add` of a module can (0806).
            let modules = by_id.get(id).and_then(|f| f.modules());
            if let Some((around, _)) = qualified_name.rsplit_once("::")
                && !modules
                    .as_deref()
                    .is_some_and(|modules| modules.split('\n').any(|module| module == around))
            {
                continue;
            }
            symbol_lookup
                .entry(name.clone())
                .or_default()
                .push(Candidate {
                    id: *id,
                    file_id: *file_id,
                    modules,
                });
        }

        let mut total_mappings = 0usize;
        let mut import_mappings = 0usize;
        let mut naming_convention_mappings = 0usize;
        let mut same_file_mappings = 0usize;
        let mut batch: Vec<TestMappingRow> = Vec::new();
        let mut processed_test_files: std::collections::HashSet<i64> =
            std::collections::HashSet::new();
        let mut content_by_path: HashMap<String, Option<Arc<str>>> = HashMap::new();

        for test in &test_functions {
            processed_test_files.insert(test.file_id);
            let key = test.path.replace('\\', "/");
            let content = match content_by_path.entry(key) {
                std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    // Another writer may have indexed a newer version than the
                    // cached one, also between two attempts.
                    let loaded = load_indexed_source(
                        self.content_cache,
                        &test.path,
                        test.content_hash.as_deref(),
                        &self.repo_path,
                    )
                    .ok();
                    e.insert(loaded).clone()
                }
            };

            if let Some(content) = content {
                let imported_names = extract_imported_names(content.as_ref(), &test.path);
                for (imported, modules) in &imported_names {
                    if let Some(candidates) = symbol_lookup.get(imported) {
                        for tested in imported_from(candidates, modules) {
                            if tested.id == test.id
                                || other_language(family(test.file_id), family(tested.file_id))
                            {
                                continue;
                            }
                            batch.push(TestMappingRow {
                                test_symbol_id: Some(test.id),
                                test_file_id: test.file_id,
                                tested_symbol_id: Some(tested.id),
                                tested_file_id: Some(tested.file_id),
                                confidence: 1.0,
                                mapping_kind: "IMPORT".to_string(),
                                evidence: Some(format!("import: {}", imported)),
                            });
                            import_mappings += 1;
                        }
                    }
                }
            }

            if is_same_file_eligible_test_path(&test.path)
                && let Some(siblings) = functions_by_file.get(&test.file_id)
            {
                for prod in siblings {
                    if prod.id == test.id {
                        continue;
                    }
                    if prod.is_test() {
                        continue;
                    }
                    if prod.name == "default" {
                        continue;
                    }
                    batch.push(TestMappingRow {
                        test_symbol_id: Some(test.id),
                        test_file_id: test.file_id,
                        tested_symbol_id: Some(prod.id),
                        tested_file_id: Some(test.file_id),
                        confidence: 0.7,
                        mapping_kind: "SAME_FILE".to_string(),
                        evidence: Some(format!("same_file: {} -> {}", test.name, prod.name)),
                    });
                    same_file_mappings += 1;
                }
            }

            let stripped_name = strip_test_prefix(&test.name);
            if stripped_name != test.name.as_str()
                && let Some(candidates) = symbol_lookup.get(stripped_name)
            {
                for tested in candidates {
                    if tested.id == test.id
                        || other_language(family(test.file_id), family(tested.file_id))
                    {
                        continue;
                    }
                    batch.push(TestMappingRow {
                        test_symbol_id: Some(test.id),
                        test_file_id: test.file_id,
                        tested_symbol_id: Some(tested.id),
                        tested_file_id: Some(tested.file_id),
                        confidence: 0.5,
                        mapping_kind: "NAMING_CONVENTION".to_string(),
                        evidence: Some(format!("naming: {} -> {}", test.name, stripped_name)),
                    });
                    naming_convention_mappings += 1;
                }
            }
        }

        self.link_test_modules(&test_functions, &mut batch)?;

        // 6. LCOV
        let mut coverage_mappings = 0;
        if let Ok(lcov_stats) = self.import_lcov_if_present(&mut batch) {
            coverage_mappings = lcov_stats.coverage_mappings;
            total_mappings += lcov_stats.total_mappings;
        }

        total_mappings += batch.len();

        let read_time = started.elapsed();
        #[cfg(test)]
        crate::index::call_graph::before_write_lock();
        // IMMEDIATE: no writer can commit between the comparison and the commit.
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .into_diagnostic()?;
        let locked = Instant::now();
        if call_graph_generation(&tx)? != generation {
            return Ok(None);
        }
        tx.execute("DELETE FROM test_mapping", [])
            .into_diagnostic()?;
        insert_rows(&tx, &batch)?;
        crate::index::test_links::mark_complete(&tx)?;
        // Without the wait for the write lock.
        let build_time = read_time + locked.elapsed();
        crate::index::test_links::set_build_ms(
            &tx,
            u64::try_from(build_time.as_millis()).unwrap_or(u64::MAX),
        )?;
        tx.commit().into_diagnostic()?;

        Ok(Some(TestMappingStats {
            total_mappings,
            import_mappings,
            naming_convention_mappings,
            same_file_mappings,
            coverage_mappings,
            files_processed: processed_test_files.len(),
        }))
    }

    /// Link a unit-test file to the module it belongs to, such as
    /// `plan/tests.rs` to `plan/mod.rs`. Such a file usually names nothing it
    /// tests (`use super::*`). A file without marked tests proves nothing and
    /// is not linked. One row for each pair of files is enough where the file
    /// name gives the module; `state_tests.rs` can be loaded under any name, so
    /// each of its tests gets a row.
    fn link_test_modules(
        &self,
        test_functions: &[&IndexedFunction],
        batch: &mut Vec<TestMappingRow>,
    ) -> Result<()> {
        let mut files: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
        {
            let conn = self.storage.get_connection();
            let mut stmt = conn
                .prepare("SELECT id, file_path FROM project_files WHERE parse_status != 'DELETED'")
                .into_diagnostic()?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .into_diagnostic()?;
            for row in rows {
                let (id, path) = row.into_diagnostic()?;
                let path = path.replace('\\', "/");
                if module_path(&path).is_some() && !is_test_path(&path) {
                    files.insert(path, id);
                }
            }
        }
        let mut linked = std::collections::HashSet::new();
        for test in test_functions.iter().filter(|test| test.is_marked_test()) {
            let path = test.path.replace('\\', "/");
            if module_path(&path).is_none() {
                continue;
            }
            let one_row = !path.ends_with("_tests.rs") && !path.ends_with("_test.rs");
            if one_row && !linked.insert(test.file_id) {
                continue;
            }
            for (tested, tested_file_id) in files
                .iter()
                .filter(|(file, _)| is_module_of_test_file(file, &path))
            {
                batch.push(TestMappingRow {
                    test_symbol_id: Some(test.id),
                    test_file_id: test.file_id,
                    tested_symbol_id: None,
                    tested_file_id: Some(*tested_file_id),
                    confidence: 0.6,
                    mapping_kind: "MODULE".to_string(),
                    evidence: Some(format!("module: {path} -> {tested}")),
                });
            }
        }
        Ok(())
    }

    fn import_lcov_if_present(&self, batch: &mut Vec<TestMappingRow>) -> Result<TestMappingStats> {
        let lcov_path = self.repo_path.join("lcov.info");
        if !lcov_path.exists() {
            return Ok(TestMappingStats {
                total_mappings: 0,
                import_mappings: 0,
                naming_convention_mappings: 0,
                same_file_mappings: 0,
                coverage_mappings: 0,
                files_processed: 0,
            });
        }

        info!("Importing coverage from {}", lcov_path.display());
        let content = std::fs::read_to_string(&lcov_path).into_diagnostic()?;

        let mut current_file_path = None;
        let mut mappings = 0;
        let conn = self.storage.get_connection();

        // 0620 (D16, D20): one `IMMEDIATE` transaction; a new record takes an
        // allocator id and supplies the `NOT NULL` `last_indexed_at`.
        let test_file_id: i64 = {
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Immediate,
            )
            .into_diagnostic()?;
            let id = match crate::index::rows::find_file_id_by_exact_path(&tx, "lcov.info")? {
                Some(id) => id,
                None => {
                    let id = crate::index::rows::FileIdAllocator::begin(&tx)?.allocate()?;
                    tx.execute(
                        "INSERT INTO project_files (id, file_path, language, parse_status, last_indexed_at) \
                         VALUES (?1, 'lcov.info', 'LCOV', 'OK', ?2)",
                        rusqlite::params![id, chrono::Utc::now().to_rfc3339()],
                    )
                    .into_diagnostic()?;
                    id
                }
            };
            tx.commit().into_diagnostic()?;
            id
        };

        let mut file_id_cache: HashMap<String, i64> = HashMap::new();

        for line in content.lines() {
            if let Some(stripped) = line.strip_prefix("SF:") {
                current_file_path = Some(stripped.to_string().replace('\\', "/"));
            } else if line == "end_of_record"
                && let Some(path) = current_file_path.take()
            {
                let file_id = if let Some(&id) = file_id_cache.get(&path) {
                    Some(id)
                } else {
                    let id: Option<i64> = conn
                        .query_row(
                            "SELECT id FROM project_files WHERE file_path = ?1",
                            [path.as_str()],
                            |row| row.get(0),
                        )
                        .ok();
                    if let Some(i) = id {
                        file_id_cache.insert(path, i);
                    }
                    id
                };

                if let Some(fid) = file_id {
                    batch.push(TestMappingRow {
                        test_symbol_id: None,
                        test_file_id,
                        tested_symbol_id: None,
                        tested_file_id: Some(fid),
                        confidence: 0.9,
                        mapping_kind: "COVERAGE".to_string(),
                        evidence: Some("lcov.info".to_string()),
                    });
                    mappings += 1;
                }
            }
        }

        Ok(TestMappingStats {
            total_mappings: mappings,
            import_mappings: 0,
            naming_convention_mappings: 0,
            same_file_mappings: 0,
            coverage_mappings: mappings,
            files_processed: 1,
        })
    }
}

/// Whether a test of one language cannot mean a function of the other by its
/// name. A C function can be called from any of them.
fn other_language(test: Option<Family>, tested: Option<Family>) -> bool {
    match (test, tested) {
        (Some(Family::C), _) | (_, Some(Family::C)) => false,
        (Some(test), Some(tested)) => test != tested,
        _ => false,
    }
}

fn insert_rows(conn: &rusqlite::Connection, rows: &[TestMappingRow]) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut insert = conn
        .prepare(
            "INSERT OR IGNORE INTO test_mapping \
             (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, confidence, mapping_kind, evidence, last_indexed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .into_diagnostic()?;
    for row in rows {
        insert
            .execute(rusqlite::params![
                row.test_symbol_id,
                row.test_file_id,
                row.tested_symbol_id,
                row.tested_file_id,
                row.confidence,
                row.mapping_kind,
                row.evidence,
                now,
            ])
            .into_diagnostic()?;
    }
    Ok(())
}

/// `b.test.ts` or `b.spec.mjs`: a test by its name, in any script extension.
pub(crate) fn is_script_test_name(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(stem, extension)| {
        let stem = stem.to_ascii_lowercase();
        matches!(
            extension.to_ascii_lowercase().as_str(),
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts"
        ) && (stem.ends_with(".test") || stem.ends_with(".spec"))
    })
}

/// `test_a.py`, `a_test.py`, `tests.py` as in Django and pytest's `conftest.py`.
fn is_python_test_name(file_name: &str) -> bool {
    file_name.rsplit_once('.').is_some_and(|(stem, extension)| {
        extension.eq_ignore_ascii_case("py")
            && (stem.starts_with("test_")
                || stem.ends_with("_test")
                || matches!(stem, "tests" | "conftest"))
    })
}

/// `a_test.cc` or `a_unittest.cpp`.
fn is_c_test_name(file_name: &str) -> bool {
    file_name.rsplit_once('.').is_some_and(|(stem, extension)| {
        matches!(extension, "c" | "cc" | "cpp" | "cxx")
            && (stem.ends_with("_test") || stem.ends_with("_unittest"))
    })
}

/// Path-only test-file heuristic (language-independent).
///
/// Works with `language = None`. Includes directory layouts (`tests/`,
/// `__tests__/`, …), a `spec` folder for the files that [`is_in_spec_tests`]
/// takes (0846), co-located suffixes (`*_test.rs`, `*.test.ts`,
/// `*_test.py`, `*_test.cc`, `*_unittest.cc`), the Python names `test_*.py`,
/// `tests.py` and `conftest.py`, and Go `*_test.go` / `_test.go` sibling
/// convention.
pub(crate) fn is_test_path(path: &str) -> bool {
    let normalized_path = path.replace('\\', "/");
    if normalized_path.starts_with("tests/")
        || normalized_path.starts_with("test/")
        || normalized_path.starts_with("__tests__/")
        || normalized_path.contains("/tests/")
        || normalized_path.contains("/test/")
        || normalized_path.contains("/__tests__/")
    {
        return true;
    }
    if normalized_path.ends_with("_test.rs")
        || normalized_path.ends_with("_tests.rs")
        || normalized_path.ends_with("_test.go")
        || is_script_test_name(&normalized_path)
    {
        return true;
    }
    if let Some(file_name) = normalized_path.rsplit('/').next()
        && (is_python_test_name(file_name) || is_c_test_name(file_name))
    {
        return true;
    }
    // Rust files whose basename is exactly `tests.rs` (not `_tests.rs`,
    // which is already matched above, and not `test.rs` / `Tests.rs`).
    if let Some(file_name) = normalized_path.rsplit('/').next()
        && file_name == "tests.rs"
    {
        return true;
    }
    is_in_spec_tests(&normalized_path)
}

/// A folder `spec` alone does not make a test (0846): it also holds product
/// code, such as a specification. Below it a file is a test by its name or by a
/// folder of test helpers. For Rust, Go, Python and C it says nothing.
fn is_in_spec_tests(path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('/').collect();
    let Some(file_name) = parts.pop() else {
        return false;
    };
    let Some(spec) = parts.iter().position(|folder| *folder == "spec") else {
        return false;
    };
    let (stem, extension) = file_name.rsplit_once('.').unwrap_or((file_name, ""));
    if matches!(
        extension.to_ascii_lowercase().as_str(),
        "rs" | "go"
            | "py"
            | "pyi"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hh"
            | "hpp"
            | "hxx"
            | "h++"
    ) {
        return false;
    }
    let named = ["spec", "test"].iter().any(|word| {
        stem == *word
            || stem
                .strip_suffix(word)
                .is_some_and(|before| before.ends_with(['.', '_', '-']))
    });
    named
        || stem.ends_with("Spec")
        || stem.ends_with("Test")
        || file_name.starts_with("spec_helper.")
        || file_name.starts_with("rails_helper.")
        || parts[spec + 1..].iter().any(|folder| {
            matches!(
                *folder,
                "support" | "helpers" | "fixtures" | "factories" | "mocks" | "__mocks__"
            )
        })
}

/// True when `test_file` holds the unit tests of the module in `file`.
///
/// - `a/tests.rs` and `a/tests/mod.rs`: `a.rs`, `a/mod.rs`, and at a crate root
///   `src/lib.rs` or `src/main.rs`.
/// - `a/tests/b.rs`: the same, and every `b.rs` or `b/mod.rs` below `a/`.
/// - `a/b_tests.rs` and `a/b_test.rs`: `a/b.rs` and `a/b/mod.rs`.
///
/// Both paths use `/`. Files outside a `src` folder have no such module.
pub(crate) fn is_module_of_test_file(file: &str, test_file: &str) -> bool {
    let (Some(module), Some(test)) = (module_path(file), module_path(test_file)) else {
        return false;
    };
    if let Some((parent, name)) = test
        .rsplit_once("/tests/")
        .or_else(|| test.strip_suffix("/tests").map(|parent| (parent, "")))
    {
        return module == parent
            || (!name.is_empty()
                && module
                    .strip_prefix(parent)
                    .filter(|rest| rest.starts_with('/'))
                    .is_some_and(|rest| rest.ends_with(&format!("/{name}"))));
    }
    test.strip_suffix("_tests")
        .or_else(|| test.strip_suffix("_test"))
        .is_some_and(|base| !base.ends_with('/') && module == base)
}

/// `src/a/mod.rs` and `src/a.rs` give `src/a`; `src/lib.rs` gives `src`.
fn module_path(file: &str) -> Option<&str> {
    let path = file.strip_suffix(".rs")?;
    if !path.split('/').any(|folder| folder == "src") {
        return None;
    }
    let root = ["/lib", "/main"]
        .into_iter()
        .find_map(|name| path.strip_suffix(name))
        .filter(|root| *root == "src" || root.ends_with("/src"));
    Some(root.or_else(|| path.strip_suffix("/mod")).unwrap_or(path))
}

/// Symbol-name (and optional language-aware) test heuristic.
///
/// Path-only classification belongs in [`is_test_path`]. Name conventions such
/// as `test_*` / `*_test` are language-agnostic; `language` is reserved for
/// future language-specific symbol rules and may be `None`.
pub(crate) fn is_test_symbol(name: &str, _path: &str, _language: Option<&str>) -> bool {
    if name.starts_with("test_") || name.ends_with("_test") {
        return true;
    }
    false
}

fn is_test_function(name: &str, file_path: &str, language: Option<&str>) -> bool {
    is_test_symbol(name, file_path, language) || is_test_path(file_path)
}

/// Product-path in-file tests only. Local copy of the 0278 picker segment
/// list — do not import `commands::test_mapping` (index ↛ commands).
fn is_same_file_eligible_test_path(path: &str) -> bool {
    if is_test_path(path) {
        return false;
    }
    let normalized = path.replace('\\', "/");
    if normalized
        .split('/')
        .filter(|seg| !seg.is_empty())
        .any(|seg| matches!(seg, "vendor" | "deps_src" | "third_party"))
    {
        return false;
    }
    let basename = normalized.rsplit('/').next().unwrap_or(normalized.as_str());
    let stem = basename.strip_suffix(".rs").unwrap_or(basename);
    stem != "test" && stem != "tests"
}

fn metadata_marks_test(raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    matches!(value.get("test"), Some(v) if v.as_str() == Some("true"))
}

fn strip_test_prefix(name: &str) -> &str {
    if let Some(stripped) = name.strip_prefix("test_") {
        return stripped;
    }
    if let Some(stripped) = name.strip_suffix("_test") {
        return stripped;
    }
    if let Some(stripped) = name.strip_prefix("it_") {
        return stripped;
    }
    if let Some(stripped) = name.strip_prefix("should_") {
        return stripped;
    }
    name
}

/// Each imported name, for Rust with the modules that stand before it.
fn extract_imported_names(content: &str, file_path: &str) -> BTreeMap<String, Vec<String>> {
    let extension = std::path::Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let names = match extension {
        "rs" => return extract_rust_imported_names(content),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            extract_typescript_imported_names(content)
        }
        "py" => extract_python_imported_names(content),
        _ => Vec::new(),
    };
    names.into_iter().map(|name| (name, Vec::new())).collect()
}

fn extract_rust_imported_names(content: &str) -> BTreeMap<String, Vec<String>> {
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut add = |name: &str, path: &str| {
        let module = path.rsplit("::").next().unwrap_or_default().trim();
        let modules = names.entry(name.to_string()).or_default();
        modules.push(module.to_string());
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("use ") {
            continue;
        }
        let use_path = trimmed
            .strip_prefix("use ")
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .trim();
        if let Some(start) = use_path.find("::{") {
            let brace_start = start + 3;
            let group_content = if let Some(end) = use_path[brace_start..].find('}') {
                &use_path[brace_start..brace_start + end]
            } else {
                &use_path[brace_start..]
            };
            for item in group_content.split(',') {
                let name = item.trim();
                if !name.is_empty() {
                    add(name, &use_path[..start]);
                }
            }
        } else {
            let (path, name) = use_path.rsplit_once("::").unwrap_or(("", use_path));
            let name = name.trim();
            if !name.is_empty() && name != "self" && name != "super" {
                add(name, path);
            }
        }
    }
    names
}

fn extract_typescript_imported_names(content: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("import ") {
            continue;
        }
        if let Some(brace_start) = trimmed.find('{') {
            if let Some(brace_end) = trimmed.find('}') {
                let group = &trimmed[brace_start + 1..brace_end];
                for item in group.split(',') {
                    let name = item.split_whitespace().next().unwrap_or("").to_string();
                    if !name.is_empty() {
                        names.push(name);
                    }
                }
            }
        } else if trimmed.starts_with("import * as ") {
            let after_as = trimmed.strip_prefix("import * as ").unwrap_or("");
            if let Some(name) = after_as.split_whitespace().next() {
                names.push(name.to_string());
            }
        } else if trimmed.starts_with("import ") && !trimmed.contains(" from ") {
        } else {
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() >= 2 && parts[0] == "import" && parts[1] != "type" {
                let name = parts[1].to_string();
                if !name.is_empty() && name != "from" && name != "{" {
                    names.push(name);
                }
            }
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

fn extract_python_imported_names(content: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("from ") {
            if let Some(import_idx) = trimmed.find(" import ") {
                let after_import = &trimmed[import_idx + 8..];
                for item in after_import.split(',') {
                    let name = item.split_whitespace().next().unwrap_or("").to_string();
                    if !name.is_empty() {
                        names.push(name);
                    }
                }
            }
        } else if trimmed.starts_with("import ") {
            let after_import = trimmed.strip_prefix("import ").unwrap_or("");
            for item in after_import.split(',') {
                let name = item.split_whitespace().next().unwrap_or("").to_string();
                if !name.is_empty() {
                    names.push(name);
                }
            }
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0620 (D7, D16): the `lcov.info` record is written in an `IMMEDIATE`
    /// transaction: with another connection holding the write lock it waits
    /// (busy handler observed), then inserts. Called directly: `extract` may
    /// write mappings first, and its caller swallows the `Result`.
    #[test]
    #[allow(non_snake_case)]
    fn test_mapping_lcov_file_row__competing_writer__waits_then_inserts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lcov.info"),
            "SF:src/a.rs
DA:1,1
end_of_record
",
        )
        .unwrap();
        let db_path = dir.path().join("ledger.db");
        let root = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let mut storage = StorageManager::init_staging(&db_path, root).unwrap();
        let (committer, calls) =
            crate::index::rows::hold_write_lock_until_busy(&db_path, storage.get_connection_mut());
        let mapper = TestMapper::new(&storage, dir.path().to_path_buf());
        let result = mapper.import_lcov_if_present(&mut Vec::new());
        let seen = committer.join().unwrap();
        result.expect("waits, then imports");
        assert!(
            seen && calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "the busy handler was not called (not an IMMEDIATE begin?)"
        );
        let rows: i64 = storage
            .get_connection()
            .query_row(
                "SELECT COUNT(*) FROM project_files WHERE file_path = 'lcov.info' AND last_indexed_at IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn test_is_test_function_prefix() {
        assert!(is_test_function("test_foo", "src/lib.rs", Some("Rust")));
    }

    #[test]
    fn test_is_test_symbol_name_conventions() {
        assert!(is_test_symbol("test_foo", "src/lib.rs", None));
        assert!(is_test_symbol("foo_test", "src/lib.rs", Some("Rust")));
        assert!(!is_test_symbol("execute_foo", "src/lib.rs", None));
    }

    #[test]
    fn test_is_test_path_generic_dirs() {
        assert!(is_test_path("tests/integration/cli.rs"));
        assert!(is_test_path("test/unit/foo.py"));
        assert!(is_test_path("src/__tests__/foo.ts"));
        assert!(is_test_path("__tests__/foo.ts"));
        // 0846: a folder `spec` alone does not make a test.
        assert!(!is_test_path("spec/foo.js"));
        assert!(!is_test_path("specs.ts"));
        assert!(is_test_path(r"src\__tests__\foo.ts"));
        assert!(!is_test_path("src/commands/foo.rs"));
    }

    #[test]
    fn test_is_test_path_language_suffixes_without_language() {
        assert!(is_test_path("src/foo_test.rs"));
        assert!(is_test_path("src/foo_tests.rs"));
        assert!(is_test_path("src/foo.test.ts"));
        assert!(is_test_path("src/foo.spec.tsx"));
        assert!(is_test_path("pkg/foo_test.py"));
        assert!(is_test_path("test_helpers.py"));
    }

    #[test]
    fn is_test_path_basename_tests_rs() {
        assert!(is_test_path("src/commands/hook_repair/tests.rs"));
        assert!(is_test_path(r"src\commands\hook_repair\tests.rs"));
        assert!(is_test_path("src/tests.rs"));
        assert!(is_test_path("tests.rs"));
        assert!(is_test_path("src/foo_tests.rs"));
        assert!(is_test_path("tests/integration/cli.rs"));
        assert!(is_test_path("src/hook_repair/tests/helper.rs"));
        assert!(!is_test_path("src/commands/test_mapping.rs"));
        assert!(!is_test_path("src/index/test_mapping.rs"));
        assert!(!is_test_path("src/contest.rs"));
        assert!(!is_test_path("src/latest.rs"));
        assert!(!is_test_path("src/test.rs"));
        assert!(!is_test_path("src/mytests.rs"));
        assert!(!is_test_path("src/Tests.rs"));
        assert!(!is_test_path("src/foo.rs"));
    }

    #[test]
    fn is_test_path_knows_names_of_python_c_and_scripts() {
        for (path, expected) in [
            ("tests.py", true),
            ("billing/tests.py", true),
            (r"billing\conftest.py", true),
            ("billing/conftest.PY", true),
            ("billing/test_core.PY", true),
            ("src/core_test.c", true),
            ("src/core_test.cc", true),
            ("src/core_test.cpp", true),
            ("src/core_unittest.cxx", true),
            ("src/core_unittest.cc", true),
            ("web/foo.TEST.mjs", true),
            ("web/foo.spec.TS", true),
            ("latest.py", false),
            ("contest.py", false),
            ("contests.py", false),
            ("mytests.py", false),
            ("app/myconftest.py", false),
            ("src/latest.cc", false),
            ("src/contest.c", false),
            ("src/unittest.cc", false),
            ("src/core_test.h", false),
            ("src/test.rs", false),
            ("web/latest.mjs", false),
            ("web/contest.ts", false),
        ] {
            assert_eq!(is_test_path(path), expected, "{path}");
        }
    }

    #[test]
    fn is_test_path_takes_a_file_below_spec_only_by_its_name_or_helper_folder() {
        for (path, expected) in [
            ("spec/user_spec.rb", true),
            ("spec/user.spec.js", true),
            ("spec/user-spec.js", true),
            ("spec/userSpec.js", true),
            ("spec/userTest.js", true),
            ("spec/user_test.js", true),
            ("spec/user.test.js", true),
            ("spec/spec.js", true),
            ("spec/test.js", true),
            ("web/spec/a/b/pricing_spec.js", true),
            (r"web\spec\pricingSpec.js", true),
            ("spec/pricing.js", false),
            ("web/spec/pricing.js", false),
            ("spec/latest.js", false),
            ("spec/contest.js", false),
            ("spec/backtest.js", false),
            ("spec/inspec.js", false),
            ("spec/specs.js", false),
            ("spec/spec_utils.js", false),
            ("spec/spec_helper.rb", true),
            ("spec/rails_helper.rb", true),
            ("spec/my_spec_helper.rb", false),
            ("spec/spec_helpers.rb", false),
            ("spec/support/db.rb", true),
            ("spec/a/helpers/db.js", true),
            ("spec/fixtures/a.json", true),
            ("spec/factories/user.rb", true),
            ("spec/mocks/api.js", true),
            ("spec/__mocks__/api.js", true),
            ("spec/helpers.ts", false),
            ("spec/support.js", false),
            ("support/spec/db.js", false),
            ("spec/supports/db.js", false),
            ("spec/openapi.yaml", false),
            ("specs/support/db.js", false),
            ("myspec/support/db.js", false),
            ("src/spec/mod.rs", false),
            ("spec/a.go", false),
            ("spec/a.py", false),
            ("spec/a.pyi", false),
            ("spec/support/a.c", false),
            ("spec/support/a.HPP", false),
            ("spec/userSpec.rs", false),
            // The other rules stay.
            ("spec/a_test.rs", true),
            ("spec/a_test.go", true),
            ("spec/test_a.py", true),
            ("spec/a_test.cc", true),
            ("spec/tests/a.js", true),
            ("test/spec/pricing.js", true),
            ("__tests__/spec/pricing.js", true),
        ] {
            assert_eq!(is_test_path(path), expected, "{path}");
        }
    }

    #[test]
    fn test_is_test_path_go_test_file() {
        assert!(is_test_path("pkg/foo_test.go"));
        assert!(is_test_path("foo_test.go"));
        assert!(is_test_path("internal/_test.go"));
        assert!(!is_test_path("pkg/foo.go"));
        assert!(!is_test_path("pkg/test_util.go"));
    }

    #[test]
    fn test_strip_test_prefix() {
        assert_eq!(strip_test_prefix("test_foo"), "foo");
    }

    #[test]
    fn test_metadata_marks_test_tolerant_parse() {
        assert!(!metadata_marks_test(None));
        assert!(!metadata_marks_test(Some("not-json")));
        assert!(!metadata_marks_test(Some("{}")));
        assert!(!metadata_marks_test(Some(r#"{"test":true}"#)));
        assert!(!metadata_marks_test(Some(r#"{"test":"false"}"#)));
        assert!(metadata_marks_test(Some(r#"{"test":"true"}"#)));
    }

    #[test]
    fn test_is_same_file_eligible_test_path_drops_tests_vendor_and_tests_rs() {
        assert!(is_same_file_eligible_test_path("src/foo.rs"));
        assert!(is_same_file_eligible_test_path("src/exec/boundary.rs"));
        assert!(!is_same_file_eligible_test_path("tests/foo.rs"));
        assert!(!is_same_file_eligible_test_path("src/verify/plan/tests.rs"));
        assert!(!is_same_file_eligible_test_path("src/test.rs"));
        assert!(!is_same_file_eligible_test_path(
            "vendor/sqlite3-src/source/sqlite3.c"
        ));
        assert!(!is_same_file_eligible_test_path("deps_src/foo.c"));
        assert!(!is_same_file_eligible_test_path("third_party/bar.c"));
        assert!(!is_same_file_eligible_test_path(
            r"vendor\sqlite3-src\source\sqlite3.c"
        ));
    }

    #[test]
    fn a_unit_test_file_belongs_to_its_module() {
        for (file, test_file, expected) in [
            ("src/plan/mod.rs", "src/plan/tests.rs", true),
            ("src/plan.rs", "src/plan/tests.rs", true),
            ("src/plan.rs", "src/plan/tests/mod.rs", true),
            ("src/lib.rs", "src/tests.rs", true),
            ("crates/x/src/main.rs", "crates/x/src/tests.rs", true),
            ("src/plan/node/mocha.rs", "src/plan/tests/mocha.rs", true),
            ("src/plan/mod.rs", "src/plan/tests/mocha.rs", true),
            ("src/graph/state.rs", "src/graph/state_tests.rs", true),
            ("src/graph/state/mod.rs", "src/graph/state_test.rs", true),
            // Neighbours and equal names elsewhere are other modules.
            ("src/plan/scoped.rs", "src/plan/tests.rs", false),
            ("src/planner.rs", "src/plan/tests.rs", false),
            ("src/other/mocha.rs", "src/plan/tests/mocha.rs", false),
            ("src/planner/mocha.rs", "src/plan/tests/mocha.rs", false),
            ("src/plan/node/xmocha.rs", "src/plan/tests/mocha.rs", false),
            ("src/lib.rs", "crates/x/src/tests.rs", false),
            ("src/scan.rs", "tests/integration/scan.rs", false),
        ] {
            assert_eq!(
                is_module_of_test_file(file, test_file),
                expected,
                "{file} {test_file}"
            );
        }
    }

    #[test]
    fn a_module_is_linked_once_to_a_test_file_that_names_nothing() {
        let storage = mapper_storage();
        let conn = storage.get_connection();
        let module = insert_file(conn, "src/plan/mod.rs");
        let tests = insert_file(conn, "src/plan/tests.rs");
        let other = insert_file(conn, "src/other.rs");
        insert_fn(conn, module, "decide", None);
        insert_fn(conn, other, "run", None);
        let marked = Some(r#"{"test":"true"}"#);
        insert_fn(conn, tests, "a_helper", None);
        let first = insert_fn(conn, tests, "checks_one", marked);
        insert_fn(conn, tests, "checks_two", marked);
        // A file of helpers proves nothing about its module.
        let helpers = insert_file(conn, "src/other/tests/helper.rs");
        insert_fn(conn, helpers, "fixture", None);

        let stats = extract_mapper(&storage);
        assert_eq!(stats.total_mappings, 1);
        let row: (i64, i64, Option<i64>, i64) = storage
            .get_connection()
            .query_row(
                "SELECT test_symbol_id, test_file_id, tested_symbol_id, tested_file_id
                 FROM test_mapping WHERE mapping_kind = 'MODULE'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, (first, tests, None, module));
    }

    #[test]
    fn the_links_and_their_mark_change_together() {
        use crate::index::test_links::{are_missing, build_ms, mark_missing, set_build_ms};
        let storage = mapper_storage();
        let conn = storage.get_connection();
        let module = insert_file(conn, "src/plan/mod.rs");
        insert_fn(conn, module, "decide", None);
        let tests = insert_file(conn, "src/plan/tests.rs");
        insert_fn(conn, tests, "checks_one", Some(r#"{"test":"true"}"#));
        let links = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM test_mapping", [], |row| row.get(0))
                .unwrap()
        };
        mark_missing(conn).unwrap();
        assert_eq!(build_ms(conn).unwrap(), None);
        extract_mapper(&storage);
        assert!(!are_missing(conn));
        assert_eq!(links(), 1);
        assert!(build_ms(conn).unwrap().is_some());
        set_build_ms(conn, 987_654).unwrap();

        // A build that fails leaves the old links and the mark.
        mark_missing(conn).unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE INSERT ON main.test_mapping
             BEGIN SELECT RAISE(ABORT, 'no'); END;",
        )
        .unwrap();
        let repo = tempfile::tempdir().unwrap();
        let failed = TestMapper::new(&storage, repo.path().to_path_buf()).extract();
        assert!(failed.is_err());
        assert!(are_missing(conn));
        assert_eq!(build_ms(conn).unwrap(), Some(987_654));
        assert_eq!(links(), 1);
    }

    #[test]
    fn a_test_file_loaded_under_any_name_links_each_of_its_tests() {
        let storage = mapper_storage();
        let conn = storage.get_connection();
        let module = insert_file(conn, "src/state.rs");
        insert_fn(conn, module, "read", None);
        let tests = insert_file(conn, "src/state_tests.rs");
        insert_fn(conn, tests, "a_helper", None);
        for name in ["checks_one", "checks_two"] {
            insert_fn(conn, tests, name, Some(r#"{"test":"true"}"#));
        }
        assert_eq!(extract_mapper(&storage).total_mappings, 2);
        // Once more: the rows are replaced, not added.
        assert_eq!(extract_mapper(&storage).total_mappings, 2);
        let rows: i64 = storage
            .get_connection()
            .query_row("SELECT COUNT(*) FROM test_mapping", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 2);
    }

    fn mapper_storage() -> crate::state::storage::StorageManager {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut conn = conn;
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .unwrap();
        crate::state::storage::StorageManager::init_from_conn(conn)
    }

    fn insert_file(conn: &rusqlite::Connection, path: &str) -> i64 {
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at)
             VALUES (?1, 'Rust', 'h', 100, 'OK', '2026-05-01T00:00:00Z')",
            [path],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_fn(
        conn: &rusqlite::Connection,
        file_id: i64,
        name: &str,
        metadata: Option<&str>,
    ) -> i64 {
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at, metadata)
             VALUES (?1, ?2, ?3, 'Function', 1, 1.0, '2026-05-01T00:00:00Z', ?4)",
            rusqlite::params![file_id, name, name, metadata],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn extract_mapper(storage: &crate::state::storage::StorageManager) -> TestMappingStats {
        TestMapper::new(storage, PathBuf::from("."))
            .extract()
            .expect("extract")
    }

    fn same_file_rows(
        storage: &crate::state::storage::StorageManager,
    ) -> Vec<(String, f64, String, String)> {
        let conn = storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT tm.mapping_kind, tm.confidence, t.symbol_name, p.symbol_name
                 FROM test_mapping tm
                 JOIN project_symbols t ON tm.test_symbol_id = t.id
                 JOIN project_symbols p ON tm.tested_symbol_id = p.id
                 WHERE tm.mapping_kind = 'SAME_FILE'
                 ORDER BY t.symbol_name, p.symbol_name",
            )
            .unwrap();
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, f64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    }

    /// A name says nothing across languages: `join` of `node:path` is no Rust
    /// function. Such a link let `verify` plan Rust tests by the name of a script.
    #[test]
    fn a_test_is_linked_only_to_code_of_its_language() {
        let repo = tempfile::tempdir().unwrap();
        let storage = mapper_storage();
        let conn = storage.get_connection();
        for (path, text, function) in [
            ("src/join.rs", "", "join"),
            ("lib/join.mjs", "", "join"),
            ("native/join.c", "", "join"),
            (
                "scripts/a.test.mjs",
                "import { join } from \"node:path\";\n",
                "test_paths",
            ),
            ("tests/b.rs", "use demo::join;\n", "test_paths"),
            ("scripts/c.test.mjs", "", "test_join"),
            ("tests/d.rs", "", "test_join"),
        ] {
            let file = repo.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
            let file_id = insert_file(conn, path);
            conn.execute(
                "UPDATE project_files SET content_hash = ?1 WHERE id = ?2",
                rusqlite::params![blake3::hash(text.as_bytes()).to_hex().to_string(), file_id],
            )
            .unwrap();
            insert_fn(conn, file_id, function, None);
        }
        TestMapper::new(&storage, repo.path().to_path_buf())
            .extract()
            .unwrap();
        let rows: Vec<String> = conn
            .prepare(
                "SELECT t.file_path || ' ' || p.file_path || ' ' || m.mapping_kind \
                 FROM test_mapping m \
                 JOIN project_files t ON t.id = m.test_file_id \
                 JOIN project_files p ON p.id = m.tested_file_id ORDER BY 1",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                "scripts/a.test.mjs lib/join.mjs IMPORT",
                "scripts/a.test.mjs native/join.c IMPORT",
                "scripts/c.test.mjs lib/join.mjs NAMING_CONVENTION",
                "scripts/c.test.mjs native/join.c NAMING_CONVENTION",
                "tests/b.rs native/join.c IMPORT",
                "tests/b.rs src/join.rs IMPORT",
                "tests/d.rs native/join.c NAMING_CONVENTION",
                "tests/d.rs src/join.rs NAMING_CONVENTION",
            ]
        );
    }

    #[test]
    fn test_same_file_maps_in_file_unit_and_skips_default() {
        let storage = mapper_storage();
        let conn = storage.get_connection();
        let file_id = insert_file(conn, "src/foo.rs");
        insert_fn(conn, file_id, "execute", None);
        insert_fn(conn, file_id, "default", None);
        insert_fn(conn, file_id, "test_basic_execution", None);

        let stats = extract_mapper(&storage);
        assert!(stats.same_file_mappings >= 1, "stats={stats:?}");

        let rows = same_file_rows(&storage);
        assert!(
            rows.iter()
                .any(|(_, _, test, prod)| test == "test_basic_execution" && prod == "execute"),
            "expected SAME_FILE test_basic_execution -> execute, got {rows:?}"
        );
        assert!(
            rows.iter().all(|(_, _, _, prod)| prod != "default"),
            "Function default must not be a tested_symbol_id: {rows:?}"
        );
        let conn = storage.get_connection();
        let tested_file: i64 = conn
            .query_row(
                "SELECT tested_file_id FROM test_mapping WHERE mapping_kind = 'SAME_FILE' LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tested_file, file_id);
        let null_tested: i64 = conn
            .query_row(
                "SELECT count(*) FROM test_mapping \
                 WHERE mapping_kind = 'SAME_FILE' AND tested_symbol_id IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            null_tested, 0,
            "SAME_FILE must never store NULL tested_symbol_id"
        );
    }

    #[test]
    fn test_same_file_skipped_for_tests_path_tests_rs_stem_and_vendor() {
        let storage = mapper_storage();
        let conn = storage.get_connection();

        let tests_id = insert_file(conn, "tests/foo.rs");
        insert_fn(conn, tests_id, "execute", None);
        insert_fn(conn, tests_id, "test_basic_execution", None);

        let tests_rs_id = insert_file(conn, "src/verify/plan/tests.rs");
        insert_fn(conn, tests_rs_id, "execute", None);
        insert_fn(conn, tests_rs_id, "test_basic_execution", None);

        let vendor_id = insert_file(conn, "vendor/sqlite3-src/source/sqlite3.c");
        insert_fn(conn, vendor_id, "test_addop_breakpoint", None);
        insert_fn(conn, vendor_id, "test_trace_breakpoint", None);
        insert_fn(conn, vendor_id, "sqlite3_exec", None);
        insert_fn(conn, vendor_id, "sqlite3_close", None);
        insert_fn(conn, vendor_id, "sqlite3_open", None);

        let stats = extract_mapper(&storage);
        assert_eq!(
            stats.same_file_mappings, 0,
            "tests/ path, tests.rs stem, and vendor must not SAME_FILE; stats={stats:?}"
        );
        assert!(
            same_file_rows(&storage).is_empty(),
            "expected zero SAME_FILE rows"
        );
    }

    #[test]
    fn test_same_file_wins_over_naming_convention_for_test_execute() {
        let storage = mapper_storage();
        let conn = storage.get_connection();
        let file_id = insert_file(conn, "src/foo.rs");
        insert_fn(conn, file_id, "execute", None);
        insert_fn(conn, file_id, "test_execute", None);

        extract_mapper(&storage);

        let conn = storage.get_connection();
        let (kind, confidence): (String, f64) = conn
            .query_row(
                "SELECT tm.mapping_kind, tm.confidence
                 FROM test_mapping tm
                 JOIN project_symbols t ON tm.test_symbol_id = t.id
                 JOIN project_symbols p ON tm.tested_symbol_id = p.id
                 WHERE t.symbol_name = 'test_execute' AND p.symbol_name = 'execute'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("row test_execute -> execute");
        assert_eq!(kind, "SAME_FILE");
        assert!(
            (confidence - 0.7).abs() < f64::EPSILON,
            "confidence={confidence}"
        );
        let naming: i64 = conn
            .query_row(
                "SELECT count(*) FROM test_mapping WHERE mapping_kind = 'NAMING_CONVENTION'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            naming, 0,
            "NAMING must lose first-wins UNIQUE to SAME_FILE for the same pair"
        );
    }

    #[test]
    fn test_same_file_maps_metadata_test_without_test_prefix() {
        let storage = mapper_storage();
        let conn = storage.get_connection();
        let file_id = insert_file(conn, "src/dto.rs");
        insert_fn(conn, file_id, "run_report", None);
        insert_fn(
            conn,
            file_id,
            "covers_from_report",
            Some(r#"{"test":"true"}"#),
        );
        insert_fn(conn, file_id, "plain_helper", None);

        extract_mapper(&storage);

        let rows = same_file_rows(&storage);
        assert!(
            rows.iter()
                .any(|(_, _, test, prod)| test == "covers_from_report" && prod == "run_report"),
            "#[test] fn without test_ prefix must SAME_FILE-map; got {rows:?}"
        );
        assert!(
            rows.iter().all(|(_, _, test, _)| test != "plain_helper"),
            "unattributed counterpart must not be a test: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(_, _, test, prod)| test == "covers_from_report" && prod == "plain_helper"),
            "plain sibling Function is an eligible SAME_FILE target; got {rows:?}"
        );
    }

    #[test]
    fn test_same_file_zero_when_only_test_functions() {
        let storage = mapper_storage();
        let conn = storage.get_connection();
        let file_id = insert_file(conn, "src/config/model.rs");
        insert_fn(conn, file_id, "test_schema_roundtrip", None);
        insert_fn(
            conn,
            file_id,
            "covers_from_report",
            Some(r#"{"test":"true"}"#),
        );

        let stats = extract_mapper(&storage);
        assert_eq!(
            stats.same_file_mappings, 0,
            "tests with zero eligible production Functions must not SAME_FILE; stats={stats:?}"
        );
        assert!(same_file_rows(&storage).is_empty());
        let null_tested: i64 = storage
            .get_connection()
            .query_row(
                "SELECT count(*) FROM test_mapping \
                 WHERE mapping_kind = 'SAME_FILE' AND tested_symbol_id IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(null_tested, 0);
    }
}
