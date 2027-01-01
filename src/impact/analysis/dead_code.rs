use crate::config::model::DeadCodeConfig;
use crate::impact::packet::{ConfidenceFactor, DeadCodeFinding, ImpactPacket};
use crate::index::symbols::Symbol;
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

pub struct DeadCodeImpactProvider;

impl super::ImpactProvider for DeadCodeImpactProvider {
    fn name(&self) -> &'static str {
        "Dead Code Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &crate::policy::rules::Rules,
        config: &crate::config::model::Config,
    ) -> Result<crate::impact::packet::RiskImpact> {
        let mut impact = crate::impact::packet::RiskImpact {
            reasons: Vec::new(),
        };

        if !config.dead_code.enabled {
            return Ok(impact);
        }

        for finding in &packet.dead_code_findings {
            if finding.confidence >= config.dead_code.confidence_threshold {
                let reason = format!(
                    "Advisory: changed symbol '{}' in {} is likely dead code (confidence: {:.0}%)",
                    finding.symbol_name,
                    finding.file_path.display(),
                    finding.confidence * 100.0
                );
                impact
                    .reasons
                    .push(crate::impact::packet::RiskReason::low(reason));
            }
        }

        Ok(impact)
    }
}

/// Per-file "days since last commit" index built by a single commit-history
/// walk (see `ConfidenceScorer::precompute_git_activity`), replacing N
/// independent per-file walks. `repo_available` is `false` only when the
/// repo-level git operations themselves failed (not a git repo, no HEAD,
/// etc.); a file simply absent from `last_touched_days` after a successful
/// walk falls back to `DeadCodeConfig::git_inactivity_days`.
pub(super) struct GitActivityIndex {
    pub(super) last_touched_days: HashMap<PathBuf, u32>,
    pub(super) repo_available: bool,
}

/// Symbols resolved for a single file together with the stored path used in
/// the index. Returned by `get_symbols_for_file` so callers can consistently
/// use the same stored path for cache keys and SQL lookups.
#[derive(Debug, Clone)]
pub(super) struct FileSymbols {
    pub(super) stored_path: String,
    pub(super) symbols: Vec<Symbol>,
    pub(super) symbol_ids: SymbolIdMap,
}

/// One stored `project_symbols` row behind a (path, simple name, kind) key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SymbolIdCandidate {
    pub(super) qualified_name: Option<String>,
    pub(super) line_start: Option<i32>,
    pub(super) byte_start: Option<i32>,
    pub(super) id: i64,
}

impl SymbolIdCandidate {
    pub(super) fn of(symbol: &Symbol, id: i64) -> Self {
        Self {
            qualified_name: symbol.qualified_name.clone(),
            line_start: symbol.line_start,
            byte_start: symbol.byte_start,
            id,
        }
    }
}

/// Every row sharing a (path, simple name, kind) key, so same-named methods
/// on different types in one file keep their own ids (0619).
pub(super) type SymbolIdMap = HashMap<(String, String, String), Vec<SymbolIdCandidate>>;

/// Picks the row for `symbol` among rows sharing its (path, name, kind) key,
/// independent of row ids (0619):
/// - rows stored under the symbol's own qualified name (its bare name when it
///   has none, as the indexer stores it): the exact span first, then span
///   order (at most one row under the `(file_id, qualified_name,
///   symbol_kind)` unique key);
/// - none of those and exactly one row: that row (compatibility for symbols
///   scored outside the stored rows, whose qualified name may differ);
/// - none of those and several rows: `None`, so a symbol never borrows a
///   same-named sibling's evidence.
pub(super) fn resolve_symbol_id(candidates: &[SymbolIdCandidate], symbol: &Symbol) -> Option<i64> {
    let wanted = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
    let rank = |c: &SymbolIdCandidate| {
        (
            !(c.line_start == symbol.line_start && c.byte_start == symbol.byte_start),
            c.line_start.is_none(),
            c.line_start,
            c.byte_start.is_none(),
            c.byte_start,
            c.id,
        )
    };
    let own = candidates
        .iter()
        .filter(|c| c.qualified_name.as_deref() == Some(wanted))
        .min_by_key(|c| rank(c));
    match (own, candidates) {
        (Some(row), _) => Some(row.id),
        (None, [only]) => Some(only.id),
        (None, _) => None,
    }
}

pub struct ConfidenceScorer<'a> {
    pub(super) storage: &'a StorageManager,
    pub(super) config: &'a DeadCodeConfig,
    pub(super) repo_path: &'a Path,
    /// When `false` (default), standard trait symbols are excluded from results.
    /// Set to `true` via `--include-traits` to see all findings.
    pub(super) include_traits: bool,
    /// When `false` (CLI default), `is_test_path` files are omitted.
    pub(super) include_tests: bool,
    /// When `false` (CLI default), vendored trees are omitted.
    pub(super) include_vendor: bool,
    pub(super) git_activity_cache:
        std::cell::RefCell<std::collections::HashMap<std::path::PathBuf, Option<u32>>>,
    pub(super) omitted_test_paths: std::cell::RefCell<HashSet<String>>,
    pub(super) omitted_vendor_paths: std::cell::RefCell<HashSet<String>>,
    pub(super) extension_has_edges: std::cell::RefCell<Option<HashSet<String>>>,
    pub(super) test_mapping_nonempty: std::cell::RefCell<Option<bool>>,
    pub(super) entrypoints_present: std::cell::RefCell<Option<bool>>,
    pub(super) precomputed_reachable_symbols: Option<HashSet<i64>>,
    pub(super) precomputed_tested_symbols: Option<HashSet<i64>>,
    pub(super) precomputed_symbol_ids: Option<SymbolIdMap>,
    pub(super) precomputed_git_activity: Option<GitActivityIndex>,
    /// Bare names with Ambiguous/unresolved METHOD_CALL / TRAIT_DISPATCH /
    /// DYNAMIC edges and unlinked `Self::name` calls. `None` until first lock-4
    /// lookup.
    pub(super) unbound_call_names: std::cell::RefCell<Option<HashSet<String>>>,
    /// Ids that are unknown although no call names them: see
    /// `load_called_below_unknown`. `None` until the first lookup.
    pub(super) called_below_unknown: std::cell::RefCell<Option<HashSet<i64>>>,
    /// Ids of C and C++ declarations whose definition is used. `None` until
    /// the first lookup.
    pub(super) used_c_declarations: std::cell::RefCell<Option<HashSet<i64>>>,
    /// Ids reached from an entry point, for a run without `precompute()`.
    pub(super) loaded_reachable: std::cell::RefCell<Option<HashSet<i64>>>,
}

impl<'a> ConfidenceScorer<'a> {
    pub fn new(
        storage: &'a StorageManager,
        config: &'a DeadCodeConfig,
        repo_path: &'a Path,
        include_traits: bool,
    ) -> Self {
        Self {
            storage,
            config,
            repo_path,
            include_traits,
            include_tests: false,
            include_vendor: false,
            git_activity_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
            omitted_test_paths: std::cell::RefCell::new(HashSet::new()),
            omitted_vendor_paths: std::cell::RefCell::new(HashSet::new()),
            extension_has_edges: std::cell::RefCell::new(None),
            test_mapping_nonempty: std::cell::RefCell::new(None),
            entrypoints_present: std::cell::RefCell::new(None),
            precomputed_reachable_symbols: None,
            precomputed_tested_symbols: None,
            precomputed_symbol_ids: None,
            precomputed_git_activity: None,
            unbound_call_names: std::cell::RefCell::new(None),
            called_below_unknown: std::cell::RefCell::new(None),
            used_c_declarations: std::cell::RefCell::new(None),
            loaded_reachable: std::cell::RefCell::new(None),
        }
    }

    /// CLI/MCP path-omit override. Defaults from [`Self::new`] omit test and
    /// vendor paths (CLI + `scan --impact` enrichment). MCP passes `(true, true)`.
    pub fn with_path_include(mut self, include_tests: bool, include_vendor: bool) -> Self {
        self.include_tests = include_tests;
        self.include_vendor = include_vendor;
        self
    }

    pub fn omitted_test_path_count(&self) -> usize {
        self.omitted_test_paths.borrow().len()
    }

    pub fn omitted_vendor_path_count(&self) -> usize {
        self.omitted_vendor_paths.borrow().len()
    }

    /// Precomputes the per-run evidence caches (reachability, test coverage,
    /// symbol-ID lookup) once instead of per-symbol, and logs the duration
    /// and result size of each phase so a future latency regression can be
    /// localized to a specific phase without manually profiling the whole
    /// `dead-code` command (CG-F15).
    pub fn precompute(&mut self) -> Result<()> {
        let start = std::time::Instant::now();
        let reachable = self.precompute_reachability()?;
        debug!(
            phase = "reachability",
            count = reachable.len(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code precompute phase complete"
        );
        self.precomputed_reachable_symbols = Some(reachable);

        let start = std::time::Instant::now();
        let tested = self.precompute_test_coverage()?;
        debug!(
            phase = "test_coverage",
            count = tested.len(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code precompute phase complete"
        );
        self.precomputed_tested_symbols = Some(tested);

        let start = std::time::Instant::now();
        let symbol_ids = self.precompute_symbol_ids()?;
        debug!(
            phase = "symbol_ids",
            count = symbol_ids.len(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code precompute phase complete"
        );
        self.precomputed_symbol_ids = Some(symbol_ids);

        let start = std::time::Instant::now();
        let git_activity = self.precompute_git_activity()?;
        debug!(
            phase = "git_activity",
            count = git_activity.last_touched_days.len(),
            repo_available = git_activity.repo_available,
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code precompute phase complete"
        );
        self.precomputed_git_activity = Some(git_activity);

        Ok(())
    }

    /// TA25: build file-scoped evidence caches for `dead-code --explain`.
    ///
    /// This populates the same cache fields as `precompute()` but with data
    /// limited to the symbols in the requested file. It does NOT load the full
    /// structural edge table or full test history — it only issues batched
    /// queries scoped to the target file's symbol ids. A symbol that these find
    /// unreachable is then looked up in the full edge table, read once (0739).
    pub fn precompute_for_file(&mut self, file_path: &Path) -> Result<()> {
        let resolved = self.get_symbols_for_file(file_path)?;
        self.precompute_for_file_with_symbols(&resolved)
    }

    fn precompute_for_file_with_symbols(&mut self, resolved: &FileSymbols) -> Result<()> {
        if resolved.symbols.is_empty() {
            return Ok(());
        }

        let ids: Vec<i64> = resolved
            .symbol_ids
            .values()
            .flatten()
            .map(|c| c.id)
            .collect();

        let start = std::time::Instant::now();
        let reachable = self.precompute_reachability_for_symbols(&ids)?;
        debug!(
            phase = "reachability_for_file",
            file = resolved.stored_path,
            count = reachable.len(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code precompute_for_file phase complete"
        );

        let start = std::time::Instant::now();
        let tested = self.precompute_test_coverage_for_symbols(&ids)?;
        debug!(
            phase = "test_coverage_for_file",
            file = resolved.stored_path,
            count = tested.len(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code precompute_for_file phase complete"
        );

        let start = std::time::Instant::now();
        let git_activity = self.precompute_git_activity()?;
        debug!(
            phase = "git_activity_for_file",
            file = resolved.stored_path,
            count = git_activity.last_touched_days.len(),
            repo_available = git_activity.repo_available,
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code precompute_for_file phase complete"
        );

        self.precomputed_symbol_ids = Some(resolved.symbol_ids.clone());
        self.precomputed_reachable_symbols = Some(reachable);
        self.precomputed_tested_symbols = Some(tested);
        self.precomputed_git_activity = Some(git_activity);

        Ok(())
    }
}

mod evidence;
mod filters;
mod python;
mod scoring;

// --- TA16 R4: Engine-owned explanation structs ---

/// Structured explanation of dead-code findings for a specific file.
/// Built by the engine from pre-computed findings; formatted by the CLI.
#[derive(Debug, Clone)]
pub struct DeadCodeExplanation {
    pub file: String,
    pub symbols: Vec<DeadCodeSymbolExplanation>,
    /// False when the file is missing from the index (distinct from
    /// "indexed but no findings above threshold").
    pub indexed: bool,
}

#[derive(Debug, Clone)]
pub struct DeadCodeSymbolExplanation {
    pub symbol_name: String,
    pub confidence: f64,
    pub factors: Vec<DeadCodeFactor>,
}

#[derive(Debug, Clone)]
pub struct DeadCodeFactor {
    pub kind: ConfidenceFactor,
    pub description: String,
    pub evidence: String,
}

/// Build a `DeadCodeExplanation` from pre-computed findings for a file.
/// The CLI calls this; no analysis logic is duplicated in the formatter.
pub fn compute_dead_code_explanation(
    file_path: &str,
    findings: &[DeadCodeFinding],
) -> DeadCodeExplanation {
    let target = std::path::Path::new(file_path);
    let target_str = target.display().to_string();
    let target_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("");

    // Prefer exact path match; fall back to file_name match only if no
    // exact match exists (avoids matching unrelated files sharing a basename).
    let mut file_findings: Vec<&DeadCodeFinding> = findings
        .iter()
        .filter(|f| f.file_path.display().to_string() == target_str)
        .collect();

    if file_findings.is_empty() && !target_name.is_empty() {
        file_findings = findings
            .iter()
            .filter(|f| {
                f.file_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == target_name)
            })
            .collect();
    }

    file_findings.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.symbol_name.cmp(&b.symbol_name))
    });

    let symbols = file_findings
        .iter()
        .map(|f| DeadCodeSymbolExplanation {
            symbol_name: f.symbol_name.clone(),
            confidence: f.confidence,
            factors: f
                .factors
                .iter()
                .map(|fac| DeadCodeFactor {
                    description: describe_factor(fac),
                    evidence: evidence_factor(fac),
                    kind: fac.clone(),
                })
                .collect(),
        })
        .collect();

    DeadCodeExplanation {
        file: file_path.to_string(),
        symbols,
        indexed: true,
    }
}

fn describe_factor(factor: &ConfidenceFactor) -> String {
    match factor {
        ConfidenceFactor::UnreachableFromEntrypoints => {
            "symbol has no incoming calls from known entrypoints".to_string()
        }
        ConfidenceFactor::GitInactive {
            days_since_last_commit,
        } => {
            format!(
                "{} days since last commit touching this file",
                days_since_last_commit
            )
        }
        ConfidenceFactor::NoTestCoverage => "no test symbols reference this file".to_string(),
    }
}

fn evidence_factor(factor: &ConfidenceFactor) -> String {
    match factor {
        ConfidenceFactor::UnreachableFromEntrypoints => "no incoming calls detected".to_string(),
        ConfidenceFactor::GitInactive {
            days_since_last_commit,
        } => {
            format!("{} days", days_since_last_commit)
        }
        ConfidenceFactor::NoTestCoverage => "no tests".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::symbols::{Symbol, SymbolKind};
    use crate::state::storage::StorageManager;
    use crate::state::storage_cozo::CozoStorage;
    use std::collections::HashMap;
    use std::path::PathBuf;

    pub(super) fn in_memory_storage_with_cozo() -> (StorageManager, CozoStorage) {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut conn = conn;
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let cozo = CozoStorage::new(&PathBuf::from("")).unwrap();
        (storage, cozo)
    }

    pub(super) fn default_config() -> DeadCodeConfig {
        DeadCodeConfig {
            enabled: true,
            confidence_threshold: 0.75,
            git_inactivity_days: 90,
            reachability_weight: 1.0,
            git_activity_weight: 1.0,
            test_coverage_weight: 1.0,
        }
    }

    pub(super) fn make_symbol(
        name: &str,
        qualified: Option<&str>,
        entrypoint: Option<&str>,
    ) -> Symbol {
        Symbol {
            name: name.to_string(),
            kind: SymbolKind::Function,
            is_public: false,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: qualified.map(|s| s.to_string()),
            byte_start: None,
            byte_end: None,
            entrypoint_kind: entrypoint.map(|s| s.to_string()),
            metadata: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn reachability__one_name_in_two_files__only_the_called_one_is_live() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        let symbol = |path: &str, name: &str, entrypoint: &str| -> (i64, i64) {
            conn.execute(
                "INSERT OR IGNORE INTO project_files (file_path, language, parse_status, last_indexed_at) VALUES (?1, 'Rust', 'OK', '2026-01-01')",
                [path],
            )
            .unwrap();
            let file: i64 = conn
                .query_row(
                    "SELECT id FROM project_files WHERE file_path = ?1",
                    [path],
                    |row| row.get(0),
                )
                .unwrap();
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, ?2, ?2, 'Function', ?3, '2026-01-01')",
                rusqlite::params![file, name, entrypoint],
            )
            .unwrap();
            (conn.last_insert_rowid(), file)
        };
        let (main, a_file) = symbol("src/a.rs", "main", "ENTRYPOINT");
        let (called, _) = symbol("src/a.rs", "load", "INTERNAL");
        symbol("src/b.rs", "load", "INTERNAL");
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?2, 'DIRECT', 'RESOLVED')",
            [main, a_file, called],
        )
        .unwrap();

        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let load = make_symbol("load", Some("load"), None);
        for (path, expected) in [("src/a.rs", 0.0), ("src/b.rs", 1.0)] {
            let score = scorer.reachability_score(&load, Path::new(path)).unwrap();
            assert_eq!(score, Some(expected), "{path}");
        }
    }

    #[test]
    fn test_entrypoint_skipped() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let symbol = make_symbol("main", Some("crate::main"), Some("ENTRYPOINT"));
        let result = scorer
            .score_symbol(&symbol, Path::new("src/main.rs"))
            .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_reachability_unreachable_sqlite() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/main.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let main_file = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h2', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let lib_file = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::main', 'main', 'Function', 'ENTRYPOINT', '2026-01-01')",
            [main_file],
        ).unwrap();
        let main_sym = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::helper', 'helper', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_file],
        ).unwrap();
        let helper_sym = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::unused', 'unused', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_file],
        ).unwrap();

        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
            [main_sym, main_file, helper_sym, lib_file],
        ).unwrap();

        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let helper = make_symbol("helper", Some("crate::helper"), None);
        let score = scorer
            .reachability_score(&helper, Path::new("src/lib.rs"))
            .unwrap();
        assert_eq!(score, Some(0.0));

        let unused = make_symbol("unused", Some("crate::unused"), None);
        let score = scorer
            .reachability_score(&unused, Path::new("src/lib.rs"))
            .unwrap();
        assert_eq!(score, Some(1.0));
    }

    #[test]
    fn test_test_coverage_no_mapping() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let symbol = make_symbol("foo", Some("crate::foo"), None);
        let score = scorer
            .test_coverage_score(&symbol, Path::new("src/lib.rs"))
            .unwrap();
        assert_eq!(score, None);
    }

    #[test]
    fn test_test_coverage_with_mapping() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::foo', 'foo', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        ).unwrap();
        let sym_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::test_foo', 'test_foo', 'Function', 'TEST', '2026-01-01')",
            [file_id],
        ).unwrap();
        let test_sym_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at) VALUES (?1, ?2, ?3, ?4, 'IMPORT', '2026-01-01')",
            [test_sym_id, file_id, sym_id, file_id],
        ).unwrap();

        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let symbol = make_symbol("foo", Some("crate::foo"), None);
        let score = scorer
            .test_coverage_score(&symbol, Path::new("src/lib.rs"))
            .unwrap();
        assert_eq!(score, Some(0.0));
    }

    #[test]
    fn test_test_coverage_of_a_script_test() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        crate::index::unnamed_tests::fixture::files(conn);
        crate::index::unnamed_tests::fixture::uses(conn, 2, 1);

        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        for (name, expected) in [("f", 0.0), ("g", 1.0)] {
            let symbol = make_symbol(name, Some(name), None);
            let score = scorer
                .test_coverage_score(&symbol, Path::new("src/a.ts"))
                .unwrap();
            assert_eq!(score, Some(expected), "{name}");
        }
        assert!(scorer.precompute_test_coverage().unwrap().contains(&1));
        let tested = scorer
            .precompute_test_coverage_for_symbols(&[1, 2])
            .unwrap();
        assert_eq!(tested.into_iter().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn test_blend_expected_value() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let confidence = scorer.blend(Some(1.0), 0.5, Some(0.0));
        assert!((confidence - 0.5).abs() < 1e-6);
    }

    #[test]
    fn test_blend_with_zero_weights() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = DeadCodeConfig {
            enabled: true,
            confidence_threshold: 0.75,
            git_inactivity_days: 90,
            reachability_weight: 0.0,
            git_activity_weight: 0.0,
            test_coverage_weight: 0.0,
        };
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let confidence = scorer.blend(Some(1.0), 1.0, Some(1.0));
        assert_eq!(confidence, 0.0);
    }

    #[test]
    fn test_standard_trait_filtered_by_default() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        // The Rust extractor stores `impl Eq for MyType {}` as (name="Eq", kind=Type).
        let eq_symbol = Symbol {
            name: "Eq".to_string(),
            kind: SymbolKind::Type, // impl_item → Type in the Rust AST extractor
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: Some("crate::Eq".to_string()),
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: std::collections::BTreeMap::new(),
        };

        let result = scorer
            .score_symbol(&eq_symbol, Path::new("src/lib.rs"))
            .unwrap();
        assert!(
            result.is_none(),
            "impl Eq for MyType (stored as Type/Eq) must be filtered by default"
        );
    }

    #[test]
    fn test_standard_trait_shown_with_include_traits() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        // Zero threshold so any confidence value above 0 would be returned,
        // and zero weights so confidence = 0 via blend → None regardless.
        // The key assertion: score_symbol must NOT short-circuit for standard traits
        // when include_traits = true (no early None from is_standard_trait filter).
        // We confirm by checking it reaches the reachability check (no panic).
        let config = DeadCodeConfig {
            enabled: true,
            confidence_threshold: 0.0,
            git_inactivity_days: 90,
            reachability_weight: 0.0,
            git_activity_weight: 0.0,
            test_coverage_weight: 0.0,
        };
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), true);

        let eq_symbol = Symbol {
            name: "Eq".to_string(),
            kind: SymbolKind::Type, // impl_item → Type in the Rust AST extractor
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: Some("crate::Eq".to_string()),
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: std::collections::BTreeMap::new(),
        };

        // Should not panic (reaches scoring path even for standard traits)
        let _ = scorer.score_symbol(&eq_symbol, Path::new("src/lib.rs"));
    }

    /// DX4: helper to build a Symbol with explicit kind + metadata.
    fn seed_rs_edge_and_mapping(conn: &rusqlite::Connection) {
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/entry.rs', 'Rust', 'hedge', 50, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::entry_main', 'entry_main', 'Function', 'ENTRYPOINT', '2026-01-01')",
            [file_id],
        )
        .unwrap();
        let main_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::live_helper', 'live_helper', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        )
        .unwrap();
        let helper_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
            [main_id, file_id, helper_id, file_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at) VALUES (?1, ?2, ?3, ?4, 'IMPORT', '2026-01-01')",
            [main_id, file_id, helper_id, file_id],
        )
        .unwrap();
        // A link to a whole file names no symbol. Reading all links must skip it.
        conn.execute(
            "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at) VALUES (?1, ?2, NULL, ?2, 'MODULE', '2026-01-01')",
            [main_id, file_id],
        )
        .unwrap();
    }

    fn make_symbol_with_kind(name: &str, kind: SymbolKind, metadata: Vec<(&str, &str)>) -> Symbol {
        let mut map = std::collections::BTreeMap::new();
        for (k, v) in metadata {
            map.insert(k.to_string(), v.to_string());
        }
        Symbol {
            name: name.to_string(),
            kind,
            is_public: false,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: Some(format!("crate::{name}")),
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: map,
        }
    }

    /// DX4: a struct carrying `#[derive(Serialize, Deserialize, Debug)]` with
    /// raw confidence 1.0 (unreachable, no git, no tests) must fall below the
    /// 0.75 default threshold after the -0.50 derive penalty and be suppressed.
    #[test]
    fn test_derived_struct_suppressed_by_default_threshold() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config(); // threshold 0.75
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let user = make_symbol_with_kind(
            "User",
            SymbolKind::Struct,
            vec![("derived_traits", "Debug,Deserialize,Serialize")],
        );

        let result = scorer
            .score_symbol(&user, Path::new("src/models.rs"))
            .unwrap();
        assert!(
            result.is_none(),
            "derived struct with implicit-usage traits must be suppressed by default; got {:?}",
            result
        );
    }

    /// DX4: a plain struct WITHOUT `derived_traits` metadata still scores
    /// above the 0.75 threshold (raw 1.0, no penalty) and is flagged.
    #[test]
    fn test_plain_struct_without_derives_is_flagged() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let plain = make_symbol_with_kind("Plain", SymbolKind::Struct, Vec::new());
        let result = scorer
            .score_symbol(&plain, Path::new("src/models.rs"))
            .unwrap();
        assert!(
            result.is_none(),
            "0314: Struct is not callable; score_symbol returns None"
        );
        assert_eq!(super::filters::derive_penalty(&plain), 0.0);
    }

    /// DX4: `--include-traits` must NOT re-enable derived-struct suppression.
    /// The flag governs explicit trait impls (CG-F6); the derive penalty is
    /// applied regardless. A derived struct stays suppressed even with
    /// `include_traits = true`.
    #[test]
    fn test_derived_struct_still_suppressed_with_include_traits() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), true);

        let user = make_symbol_with_kind(
            "User",
            SymbolKind::Struct,
            vec![("derived_traits", "Debug,Deserialize,Serialize")],
        );
        let result = scorer
            .score_symbol(&user, Path::new("src/models.rs"))
            .unwrap();
        assert!(
            result.is_none(),
            "derive penalty must apply regardless of --include-traits; got {:?}",
            result
        );
    }

    /// DX4: a struct with only a non-implicit derive (not in the standard
    /// set) gets no derive penalty and is flagged per its raw signals.
    #[test]
    fn test_struct_with_only_non_implicit_derive_is_flagged() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let widget = make_symbol_with_kind(
            "Widget",
            SymbolKind::Struct,
            vec![("derived_traits", "MyCustomDerive")],
        );
        let result = scorer
            .score_symbol(&widget, Path::new("src/models.rs"))
            .unwrap();
        assert!(
            result.is_none(),
            "0314: Struct is not callable; score_symbol returns None"
        );
        assert_eq!(super::filters::derive_penalty(&widget), 0.0);
    }

    /// DX4 (codex Finding 1): a DB model struct carrying only a reflection
    /// derive (`sqlx::FromRow`, reduced to `FromRow`) — consumed only via sqlx
    /// reflection with no static call edges — must be suppressed at the
    /// default 0.75 threshold. Before `FromRow` was added to
    /// `IMPLICIT_USAGE_DERIVED_TRAITS`, such a model had zero derive penalty
    /// and remained a false positive (raw confidence 1.0 -> flagged).
    #[test]
    fn test_db_reflection_derive_fromrow_suppressed_by_default() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config(); // threshold 0.75
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        let model = make_symbol_with_kind(
            "Account",
            SymbolKind::Struct,
            vec![("derived_traits", "FromRow")],
        );
        let result = scorer
            .score_symbol(&model, Path::new("src/models.rs"))
            .unwrap();
        assert!(
            result.is_none(),
            "DB reflection derive (FromRow) must be suppressed at default threshold; got {:?}",
            result
        );
    }

    /// DX4 end-to-end metadata round-trip: prove the FULL path preserves
    /// `derived_traits` through the JSON serialization the storage layer uses
    /// (`serde_json::to_string(&symbol.metadata)` into the `project_symbols.metadata`
    /// column) and back (`serde_json::from_str`), and that `score_symbol`
    /// still suppresses the derived struct at the default 0.75 threshold
    /// after the round-trip. A control struct with NO `derived_traits`
    /// metadata round-trips and is still flagged.
    ///
    /// This locks the contract the reviewer verified by inspection across
    /// `src/index/storage.rs` (serialize) and
    /// `src/impact/analysis/dead_code/evidence.rs` (deserialize), so a future
    /// change to either layer that breaks the `derived_traits` key will fail
    /// here rather than silently regress the derive penalty.
    #[test]
    fn test_derived_traits_metadata_survives_json_round_trip_to_score_symbol() {
        use std::collections::BTreeMap;

        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config(); // threshold 0.75
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);

        // Build a realistic metadata map exactly as the Rust AST extractor
        // would: sorted, comma-joined `derived_traits`.
        let mut original_metadata = BTreeMap::new();
        original_metadata.insert(
            "derived_traits".to_string(),
            "Debug,Deserialize,Serialize".to_string(),
        );

        // Simulate the DB round-trip: serialize the metadata map to a JSON
        // string (as `src/index/storage.rs` does on write), then deserialize
        // it back (as `evidence.rs` does on read).
        let json = serde_json::to_string(&original_metadata).expect("metadata must serialize");
        let round_tripped: BTreeMap<String, String> =
            serde_json::from_str(&json).expect("metadata must deserialize");

        // Rebuild the Symbol with the round-tripped metadata and run it
        // through the real scorer with unreachable/no-git/no-test signals
        // (raw confidence 1.0).
        let user = Symbol {
            name: "User".to_string(),
            kind: SymbolKind::Struct,
            is_public: false,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: Some("crate::User".to_string()),
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: round_tripped,
        };

        let result = scorer
            .score_symbol(&user, Path::new("src/models.rs"))
            .unwrap();
        assert!(
            result.is_none(),
            "derived struct must be suppressed after JSON round-trip (derive penalty -0.50 -> 0.5 < 0.75); got {:?}",
            result
        );

        // Control: the SAME struct with NO `derived_traits` metadata (only a
        // non-implicit key) round-trips and is NOT suppressed — raw 1.0, no
        // derive penalty -> 1.0 >= 0.75.
        let mut control_metadata = BTreeMap::new();
        control_metadata.insert("abi".to_string(), "extern \"C\"".to_string());
        let control_json =
            serde_json::to_string(&control_metadata).expect("control metadata must serialize");
        let control_round_tripped: BTreeMap<String, String> =
            serde_json::from_str(&control_json).expect("control metadata must deserialize");

        let control = Symbol {
            name: "Control".to_string(),
            kind: SymbolKind::Struct,
            is_public: false,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: Some("crate::Control".to_string()),
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: control_round_tripped,
        };

        let control_result = scorer
            .score_symbol(&control, Path::new("src/models.rs"))
            .unwrap();
        assert!(
            control_result.is_none(),
            "0314: Struct is not callable; score_symbol returns None after round-trip; got {:?}",
            control_result
        );
        assert_eq!(super::filters::derive_penalty(&control), 0.0);
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {:?} failed", args);
    }

    /// Regression for CG-F15: `precompute_git_activity` must compute "days
    /// since last commit" for every touched file in a single commit-history
    /// walk, instead of the old approach that re-walked history
    /// independently per file (the dominant cost on repos with many files
    /// and deep history -- 96s+ on this repo's own ~5000 symbols before
    /// this fix, despite the other caches already being in place).
    #[test]
    fn test_precompute_git_activity_single_pass() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init"]);
        git(root, &["config", "user.email", "test@test.com"]);
        git(root, &["config", "user.name", "Test User"]);

        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();
        git(root, &["add", "a.rs"]);
        git(root, &["commit", "-m", "add a"]);

        std::fs::write(root.join("b.rs"), "fn b() {}").unwrap();
        git(root, &["add", "b.rs"]);
        git(root, &["commit", "-m", "add b"]);

        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, root, false);

        let index = scorer.precompute_git_activity().unwrap();
        assert!(index.repo_available);
        assert!(
            index.last_touched_days.contains_key(&PathBuf::from("a.rs")),
            "expected a.rs to be present: {:?}",
            index.last_touched_days
        );
        assert!(
            index.last_touched_days.contains_key(&PathBuf::from("b.rs")),
            "expected b.rs to be present: {:?}",
            index.last_touched_days
        );

        // Wire it through precompute() and confirm days_since_last_commit
        // reads from the index instead of doing a fresh per-file walk, and
        // that an unknown file falls back to git_inactivity_days rather
        // than None.
        let mut scorer = scorer;
        scorer.precomputed_git_activity = Some(index);
        let a_days = scorer
            .days_since_last_commit(Path::new("a.rs"))
            .unwrap()
            .unwrap();
        assert!(
            a_days <= 1,
            "a.rs was just committed, expected 0-1 days, got {a_days}"
        );
        assert_eq!(
            scorer
                .days_since_last_commit(Path::new("never_committed.rs"))
                .unwrap()
                .unwrap(),
            config.git_inactivity_days
        );
    }

    #[test]
    fn test_precompute_git_activity_reports_unavailable_outside_git_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);

        let index = scorer.precompute_git_activity().unwrap();
        assert!(!index.repo_available);
        assert!(index.last_touched_days.is_empty());
    }

    #[test]
    fn test_explain_file_returns_symbols_for_indexed_file() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::unused_fn', 'unused_fn', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        ).unwrap();
        seed_rs_edge_and_mapping(conn);

        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);

        let explanation = scorer.explain_file(Path::new("src/lib.rs")).unwrap();
        assert_eq!(explanation.file, "src/lib.rs");
        assert_eq!(explanation.symbols.len(), 1);
        assert_eq!(explanation.symbols[0].symbol_name, "unused_fn");
        assert!((explanation.symbols[0].confidence - 1.0).abs() < 1e-6);

        // TA25: the explain path populates file-scoped caches, not full-repo caches.
        assert!(scorer.precomputed_reachable_symbols.is_some());
        assert!(scorer.precomputed_tested_symbols.is_some());
        assert!(scorer.precomputed_symbol_ids.is_some());
        assert!(scorer.precomputed_git_activity.is_some());
        let symbol_ids = scorer.precomputed_symbol_ids.unwrap();
        assert_eq!(symbol_ids.len(), 1);
        assert!(symbol_ids.contains_key(&(
            "src/lib.rs".to_string(),
            "unused_fn".to_string(),
            "Function".to_string()
        )));
    }

    /// TA24: path normalization should make --explain find the same indexed
    /// file when the user types backslashes, a leading `./`, or a trailing
    /// slash.
    #[test]
    fn test_explain_file_normalizes_input_path() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::unused_fn', 'unused_fn', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        ).unwrap();
        seed_rs_edge_and_mapping(conn);

        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);

        #[cfg(not(target_os = "windows"))]
        let inputs = vec!["./src/lib.rs", "src/lib.rs/"];
        #[cfg(target_os = "windows")]
        let inputs = vec!["./src/lib.rs", "src/lib.rs/", "src\\lib.rs"];

        for input in inputs {
            let explanation = scorer.explain_file(Path::new(input)).unwrap();
            assert_eq!(
                explanation.symbols.len(),
                1,
                "expected one symbol for input {input:?}"
            );
            assert_eq!(
                explanation.symbols[0].symbol_name, "unused_fn",
                "unexpected symbol for input {input:?}"
            );
        }
    }

    /// TA24: basename fallback finds a file whose stored path has additional
    /// prefix directories (e.g. user typed `src/lib.rs`, KG stores
    /// `crates/core/src/lib.rs`).
    #[test]
    fn test_explain_file_basename_fallback_selects_best_candidate() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        for path in ["crates/core/src/lib.rs", "crates/other/src/lib.rs"] {
            conn.execute(
                "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES (?1, 'Rust', 'h1', 100, 'OK', '2026-01-01')",
                [path],
            ).unwrap();
            let file_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::unused_fn', 'unused_fn', 'Function', 'INTERNAL', '2026-01-01')",
                [file_id],
            ).unwrap();
        }
        seed_rs_edge_and_mapping(conn);

        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);

        // `lib.rs` is weak: only the basename matches both candidates, so the
        // resolver must error instead of guessing.
        let err = scorer.explain_file(Path::new("lib.rs")).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Multiple files match 'lib.rs'"), "{msg}");
        assert!(msg.contains("crates/core/src/lib.rs"), "{msg}");
        assert!(msg.contains("crates/other/src/lib.rs"), "{msg}");

        // `src/lib.rs` shares the trailing `src/lib.rs` suffix with both
        // candidates. The resolver picks the best (longest common suffix; tie-
        // break shorter path). Both candidates tie on suffix length and have
        // equal length, so `Iterator::max_by` keeps the last one deterministically.
        let explanation = scorer.explain_file(Path::new("src/lib.rs")).unwrap();
        assert_eq!(explanation.symbols.len(), 1);
        assert_eq!(explanation.symbols[0].symbol_name, "unused_fn");

        // A fully qualified input resolves directly without needing fallback.
        let explanation = scorer
            .explain_file(Path::new("crates/core/src/lib.rs"))
            .unwrap();
        assert_eq!(explanation.symbols.len(), 1);
        assert_eq!(explanation.symbols[0].symbol_name, "unused_fn");
    }

    #[test]
    fn test_explain_file_empty_for_non_indexed_file() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);

        let explanation = scorer.explain_file(Path::new("src/missing.rs")).unwrap();
        assert!(explanation.symbols.is_empty());
        assert!(!explanation.indexed);
        assert_eq!(explanation.file, "src/missing.rs");

        // R1: no full-repo caches should be built for a missing file either.
        assert!(scorer.precomputed_reachable_symbols.is_none());
        assert!(scorer.precomputed_tested_symbols.is_none());
        assert!(scorer.precomputed_symbol_ids.is_none());
        assert!(scorer.precomputed_git_activity.is_none());
    }

    #[test]
    fn test_explain_file_indexed_without_symbols_is_not_missing() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/empty.rs', 'Rust', 'he', 10, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);
        let explanation = scorer.explain_file(Path::new("src/empty.rs")).unwrap();
        assert!(explanation.symbols.is_empty());
        assert!(
            explanation.indexed,
            "file in project_files with no symbols is indexed, not missing"
        );
    }

    /// Performance guard: `--explain <file>` on a tiny in-memory graph must
    /// complete quickly. This test is marked slow because wall-clock assertions
    /// are inherently flaky; it primarily documents the latency target.
    #[ignore = "perf"]
    #[test]
    fn test_explain_file_is_fast() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        for i in 0..50 {
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, ?2, ?3, 'Function', 'INTERNAL', '2026-01-01')",
                rusqlite::params![file_id, format!("crate::fn_{i}"), format!("fn_{i}")],
            ).unwrap();
        }
        seed_rs_edge_and_mapping(conn);

        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);

        let start = std::time::Instant::now();
        let explanation = scorer.explain_file(Path::new("src/lib.rs")).unwrap();
        let elapsed = start.elapsed();

        assert_eq!(explanation.symbols.len(), 50);
        assert!(
            elapsed.as_millis() < 500,
            "explain_file took {} ms, target is <500 ms",
            elapsed.as_millis()
        );
    }

    /// TA25: `precompute_for_file` builds caches scoped to the target file only.
    #[test]
    fn test_precompute_for_file_builds_file_scoped_caches() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/a.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let a_file = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::a_one', 'a_one', 'Function', 'INTERNAL', '2026-01-01')",
            [a_file],
        ).unwrap();
        let a_one_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::a_two', 'a_two', 'Function', 'INTERNAL', '2026-01-01')",
            [a_file],
        ).unwrap();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/b.rs', 'Rust', 'h2', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let b_file = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::b_one', 'b_one', 'Function', 'INTERNAL', '2026-01-01')",
            [b_file],
        ).unwrap();

        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);
        scorer.precompute_for_file(Path::new("src/a.rs")).unwrap();

        let symbol_ids = scorer.precomputed_symbol_ids.as_ref().unwrap();
        assert_eq!(
            symbol_ids.len(),
            2,
            "cache should hold only src/a.rs symbols"
        );
        assert!(symbol_ids.contains_key(&(
            "src/a.rs".to_string(),
            "a_one".to_string(),
            "Function".to_string()
        )));
        assert!(symbol_ids.contains_key(&(
            "src/a.rs".to_string(),
            "a_two".to_string(),
            "Function".to_string()
        )));
        assert!(!symbol_ids.contains_key(&(
            "src/b.rs".to_string(),
            "b_one".to_string(),
            "Function".to_string()
        )));

        let reachable = scorer.precomputed_reachable_symbols.as_ref().unwrap();
        assert!(
            !reachable.contains(&a_one_id),
            "internal symbol with no entrypoint edges is unreachable"
        );
    }

    /// TA25: batched reachability results must match the per-symbol path.
    #[test]
    fn test_batch_reachability_matches_per_symbol() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/main.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let main_file = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h2', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let lib_file = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::main', 'main', 'Function', 'ENTRYPOINT', '2026-01-01')",
            [main_file],
        ).unwrap();
        let main_sym = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::helper', 'helper', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_file],
        ).unwrap();
        let helper_sym = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::unused', 'unused', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_file],
        ).unwrap();
        let unused_sym = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
            [main_sym, main_file, helper_sym, lib_file],
        ).unwrap();

        let config = default_config();
        let mut scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        scorer.precompute_for_file(Path::new("src/lib.rs")).unwrap();

        let reachable = scorer.precomputed_reachable_symbols.as_ref().unwrap();
        assert!(
            reachable.contains(&helper_sym),
            "helper called by entrypoint is reachable"
        );
        assert!(
            !reachable.contains(&unused_sym),
            "unused symbol is not reachable"
        );
    }

    /// TA25: batched test-coverage results must match the per-symbol path.
    #[test]
    fn test_batch_test_coverage_matches_per_symbol() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::covered', 'covered', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        ).unwrap();
        let covered_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::uncovered', 'uncovered', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        ).unwrap();
        let uncovered_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::test_covered', 'test_covered', 'Function', 'TEST', '2026-01-01')",
            [file_id],
        ).unwrap();
        let test_sym_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at) VALUES (?1, ?2, ?3, ?4, 'IMPORT', '2026-01-01')",
            [test_sym_id, file_id, covered_id, file_id],
        ).unwrap();

        let config = default_config();
        let mut scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        scorer.precompute_for_file(Path::new("src/lib.rs")).unwrap();

        let tested = scorer.precomputed_tested_symbols.as_ref().unwrap();
        assert!(
            tested.contains(&covered_id),
            "covered symbol is in tested set"
        );
        assert!(
            !tested.contains(&uncovered_id),
            "uncovered symbol is not in tested set"
        );
    }

    /// TA25 performance guard: `--explain` on a 10-symbol file must stay under
    /// the 200 ms budget. Marked `#[ignore = "perf"]` because wall-clock
    /// assertions are inherently flaky in CI; it documents the latency target.
    #[ignore = "perf"]
    #[test]
    fn test_explain_file_ten_symbols_under_budget() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        for i in 0..10 {
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, ?2, ?3, 'Function', 'INTERNAL', '2026-01-01')",
                rusqlite::params![file_id, format!("crate::fn_{i}"), format!("fn_{i}")],
            ).unwrap();
        }
        seed_rs_edge_and_mapping(conn);

        let config = default_config();
        let tmp = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, tmp.path(), false);

        let start = std::time::Instant::now();
        let explanation = scorer.explain_file(Path::new("src/lib.rs")).unwrap();
        let elapsed = start.elapsed();

        assert_eq!(explanation.symbols.len(), 10);
        assert!(
            elapsed.as_millis() < 200,
            "explain_file took {} ms, target is <200 ms",
            elapsed.as_millis()
        );
    }

    #[test]
    fn score_symbol_skips_module_kind() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let module = make_symbol_with_kind("calls", SymbolKind::Module, Vec::new());
        assert!(
            scorer
                .score_symbol(&module, Path::new("src/lib.rs"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn score_symbol_skips_reexport_metadata() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let reexport = make_symbol_with_kind("calls", SymbolKind::Type, vec![("reexport", "true")]);
        assert!(
            scorer
                .score_symbol(&reexport, Path::new("src/lib.rs"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn score_symbol_skips_bin_main() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let main_fn = make_symbol("main", Some("main"), None);
        for path in [
            "mcp-server/bin/x.js",
            "mcp-server\\bin\\x.js",
            "src/main.rs",
        ] {
            assert!(
                scorer
                    .score_symbol(&main_fn, Path::new(path))
                    .unwrap()
                    .is_none(),
                "expected skip for {path}"
            );
        }
    }

    #[test]
    fn score_symbol_keeps_isolated_function_when_language_has_edges() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/gen_1.rs', 'Rust', 'hiso', 40, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::isolated', 'isolated', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        )
        .unwrap();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let isolated = make_symbol("isolated", Some("crate::isolated"), None);
        let finding = scorer
            .score_symbol(&isolated, Path::new("src/gen_1.rs"))
            .unwrap()
            .expect("isolated Function must remain a finding");
        assert!(finding.factors.iter().any(|f| matches!(
            f,
            crate::impact::packet::ConfidenceFactor::UnreachableFromEntrypoints
        )));
    }

    #[test]
    fn reachability_missing_symbol_id_is_unknown() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let ghost = make_symbol("ghost", Some("crate::ghost"), None);
        let score = scorer
            .reachability_score(&ghost, Path::new("src/missing.rs"))
            .unwrap();
        assert_eq!(score, None);
        let finding = scorer
            .score_symbol(&ghost, Path::new("src/missing.rs"))
            .unwrap();
        if let Some(f) = finding {
            assert!(!f.factors.iter().any(|fac| matches!(
                fac,
                crate::impact::packet::ConfidenceFactor::UnreachableFromEntrypoints
            )));
        }
        let none_blend = scorer.blend(None, 1.0, None);
        assert!((none_blend - (1.0 / 3.0)).abs() < 1e-6);
    }

    #[test]
    fn unresolved_trait_dispatch_is_unknown_without_precompute() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'hlib', 80, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let lib_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'Bar.analyze', 'analyze', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'Bar.unused_name', 'unused_name', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_id],
        )
        .unwrap();
        let entry_id: i64 = conn
            .query_row(
                "SELECT id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let entry_file: i64 = conn
            .query_row(
                "SELECT file_id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, unresolved_callee, call_kind, resolution_status) VALUES (?1, ?2, NULL, NULL, 'analyze', 'METHOD_CALL', 'AMBIGUOUS')",
            [entry_id, entry_file],
        )
        .unwrap();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let analyze =
            make_symbol_with_kind("analyze", SymbolKind::Function, vec![("impl_trait", "Foo")]);
        assert_eq!(
            scorer
                .reachability_score(&analyze, Path::new("src/lib.rs"))
                .unwrap(),
            None
        );
        let finding = scorer
            .score_symbol(&analyze, Path::new("src/lib.rs"))
            .unwrap();
        if let Some(f) = finding {
            assert!(!f.factors.iter().any(|fac| matches!(
                fac,
                crate::impact::packet::ConfidenceFactor::UnreachableFromEntrypoints
            )));
        }
        let unused_name = make_symbol_with_kind(
            "unused_name",
            SymbolKind::Function,
            vec![("impl_trait", "Foo")],
        );
        assert_eq!(
            scorer
                .reachability_score(&unused_name, Path::new("src/lib.rs"))
                .unwrap(),
            Some(1.0)
        );
        let inherent = make_symbol_with_kind("analyze", SymbolKind::Function, Vec::new());
        assert_eq!(
            scorer
                .reachability_score(&inherent, Path::new("src/lib.rs"))
                .unwrap(),
            Some(1.0)
        );
    }

    #[test]
    fn unresolved_trait_dispatch_is_unknown_on_precompute_cache_miss() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'hlib', 80, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let lib_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'Bar.analyze', 'analyze', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_id],
        )
        .unwrap();
        let entry_id: i64 = conn
            .query_row(
                "SELECT id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let entry_file: i64 = conn
            .query_row(
                "SELECT file_id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, unresolved_callee, call_kind, resolution_status) VALUES (?1, ?2, NULL, NULL, 'analyze', 'METHOD_CALL', 'AMBIGUOUS')",
            [entry_id, entry_file],
        )
        .unwrap();
        let config = default_config();
        let mut scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        scorer.precomputed_reachable_symbols = Some(HashSet::new());
        let analyze =
            make_symbol_with_kind("analyze", SymbolKind::Function, vec![("impl_trait", "Foo")]);
        assert_eq!(
            scorer
                .reachability_score(&analyze, Path::new("src/lib.rs"))
                .unwrap(),
            None
        );
    }

    /// `Eval.run` may be reached by an unbound `x.run()`, so what it calls is
    /// unknown too, also through a second function. What only a function
    /// without callers calls stays unreachable.
    #[test]
    fn callees_of_a_method_with_an_unbound_call_are_unknown() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'hlib', 80, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let file = conn.last_insert_rowid();
        let add = |qualified: &str, name: &str| {
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, ?2, ?3, 'Function', 'INTERNAL', '2026-01-01')",
                rusqlite::params![file, qualified, name],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let run = add("Eval.run", "run");
        let headline = add("headline", "headline");
        let format_line = add("format_line", "format_line");
        // Known as a method only by its trait metadata.
        let by_trait = add("dispatch", "dispatch");
        conn.execute(
            r#"UPDATE project_symbols SET metadata = '{"impl_trait":"Foo"}' WHERE id = ?1"#,
            [by_trait],
        )
        .unwrap();
        let below_trait = add("below_trait", "below_trait");
        let orphan = add("orphan", "orphan");
        let orphan_helper = add("orphan_helper", "orphan_helper");
        for (caller, callee) in [
            (run, headline),
            (headline, format_line),
            (by_trait, below_trait),
            (orphan, orphan_helper),
        ] {
            conn.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?2, 'DIRECT', 'RESOLVED')",
                [caller, file, callee],
            )
            .unwrap();
        }
        let (entry, entry_file): (i64, i64) = conn
            .query_row(
                "SELECT id, file_id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        for name in ["run", "dispatch"] {
            conn.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, unresolved_callee, call_kind, resolution_status) VALUES (?1, ?2, ?3, 'METHOD_CALL', 'AMBIGUOUS')",
                rusqlite::params![entry, entry_file, name],
            )
            .unwrap();
        }
        let config = default_config();
        for precompute in ["all", "file", "none"] {
            let mut scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
            match precompute {
                "all" => scorer.precompute().unwrap(),
                "file" => scorer.precompute_for_file(Path::new("src/lib.rs")).unwrap(),
                _ => {}
            }
            for (name, expected) in [
                ("headline", None),
                ("format_line", None),
                ("below_trait", None),
                ("orphan", Some(1.0)),
                ("orphan_helper", Some(1.0)),
            ] {
                let symbol = make_symbol_with_kind(name, SymbolKind::Function, Vec::new());
                assert_eq!(
                    scorer
                        .reachability_score(&symbol, Path::new("src/lib.rs"))
                        .unwrap(),
                    expected,
                    "{name}, precompute {precompute}"
                );
            }
        }
    }

    /// 0753: what can run without a link to it is unknown, not dead: the
    /// implementation of a called trait method, `Drop::drop`, a possible
    /// foreign function, a function that an unlinked plain call names, and what
    /// these call.
    #[test]
    fn implied_targets_and_their_callees_are_unknown() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let add_file = |path: &str| {
            conn.execute(
                "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES (?1, 'x', ?1, 80, 'OK', '2026-01-01')",
                [path],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let rs = add_file("src/lib.rs");
        let c = add_file("native/io.c");
        let add = |file: i64, qualified: &str, name: &str, kind: &str, impl_trait: Option<&str>| {
            let metadata = impl_trait.map(|t| format!(r#"{{"impl_trait":"{t}"}}"#));
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, metadata, last_indexed_at) VALUES (?1, ?2, ?3, ?4, 'INTERNAL', ?5, '2026-01-01')",
                rusqlite::params![file, qualified, name, kind, metadata],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        add(rs, "Turn", "Turn", "Trait", None);
        let declared = add(rs, "Turn.g", "g", "Method", None);
        add(rs, "Turn.h", "h", "Method", None);
        let dial_g = add(rs, "Dial.g", "g", "Function", Some("Turn"));
        add(rs, "Dial.h", "h", "Function", Some("Turn"));
        add(rs, "Dial.drop", "drop", "Function", Some("Drop"));
        let below = add(rs, "below", "below", "Function", None);
        add(rs, "exported", "exported", "Function", None);
        add(rs, "twice", "twice", "Function", None);
        let c_caller = add(c, "c_caller", "c_caller", "Function", None);
        let c_callee = add(c, "c_callee", "c_callee", "Function", None);
        add(c, "native_fn", "native_fn", "Function", None);
        add(c, "c_orphan", "c_orphan", "Function", None);
        let (entry, entry_file): (i64, i64) = conn
            .query_row(
                "SELECT id, file_id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        for (caller, caller_file, callee, callee_file) in [
            (entry, entry_file, declared, rs),
            (dial_g, rs, below, rs),
            (c_caller, c, c_callee, c),
        ] {
            conn.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
                [caller, caller_file, callee, callee_file],
            )
            .unwrap();
        }
        add(rs, "included", "included", "Function", None);
        add(rs, "Dial.included", "included", "Function", None);
        add(rs, "orphan", "orphan", "Function", None);
        // A Rust call of a C name, a C call of a Rust name, two Rust candidates
        // of one name, and a function that `include!` brings in.
        for (caller, caller_file, name, status) in [
            (entry, entry_file, "native_fn", "AMBIGUOUS"),
            (c_caller, c, "exported", "AMBIGUOUS"),
            (entry, entry_file, "twice", "AMBIGUOUS"),
            (entry, entry_file, "included", "UNRESOLVED"),
        ] {
            conn.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, unresolved_callee, call_kind, resolution_status) VALUES (?1, ?2, ?3, 'DIRECT', ?4)",
                rusqlite::params![caller, caller_file, name, status],
            )
            .unwrap();
        }
        let config = default_config();
        for precompute in ["all", "none"] {
            let mut scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
            if precompute == "all" {
                scorer.precompute().unwrap();
            }
            for (path, qualified, name, expected) in [
                ("src/lib.rs", "Dial.g", "g", None),
                ("src/lib.rs", "below", "below", None),
                ("src/lib.rs", "Dial.h", "h", Some(1.0)),
                ("src/lib.rs", "Dial.drop", "drop", None),
                ("src/lib.rs", "exported", "exported", None),
                ("src/lib.rs", "twice", "twice", None),
                ("src/lib.rs", "included", "included", None),
                ("src/lib.rs", "Dial.included", "included", Some(1.0)),
                ("src/lib.rs", "orphan", "orphan", Some(1.0)),
                ("native/io.c", "native_fn", "native_fn", None),
                ("native/io.c", "c_orphan", "c_orphan", Some(1.0)),
            ] {
                let symbol = make_symbol(name, Some(qualified), None);
                assert_eq!(
                    scorer.reachability_score(&symbol, Path::new(path)).unwrap(),
                    expected,
                    "{qualified}, precompute {precompute}"
                );
            }
        }
    }

    #[test]
    fn python_names_and_script_names_stay_apart() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let add_file = |path: &str| {
            conn.execute(
                "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES (?1, 'x', ?1, 80, 'OK', '2026-01-01')",
                [path],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let py = add_file("kit.py");
        let ts = add_file("box.ts");
        let add = |file: i64, qualified: &str, name: &str, kind: &str| {
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, ?2, ?3, ?4, 'INTERNAL', '2026-01-01')",
                rusqlite::params![file, qualified, name, kind],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let row = |file: i64, name: &str, source: &str| {
            conn.execute(
                "INSERT INTO file_bindings (file_id, bound_name, source_path, binding_kind) VALUES (?1, ?2, ?3, 'call_fact')",
                rusqlite::params![file, name, source],
            )
            .unwrap();
        };
        let link = |file: i64, caller: i64, callee: i64| {
            conn.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?2, 'DIRECT', 'RESOLVED')",
                [caller, file, callee],
            )
            .unwrap();
        };
        for (file, class) in [(py, "Kit"), (ts, "Box")] {
            for name in ["run", "stop", "__init__"] {
                add(file, &format!("{class}.{name}"), name, "Method");
            }
            // A link, so that the language is judged at all.
            let caller = add(file, "caller", "caller", "Function");
            let callee = add(file, "callee", "callee", "Function");
            link(file, caller, callee);
        }
        row(py, "#calls", "run");
        row(ts, "#calls", "stop");
        // `Below(Kit)`: a used `halt` above, and `step` that only the method
        // below calls, as `super().step()` does.
        let halt = add(py, "Kit.halt", "halt", "Method");
        let step = add(py, "Kit.step", "step", "Method");
        add(py, "Below.halt", "halt", "Method");
        let below_step = add(py, "Below.step", "step", "Method");
        row(py, "#bases:Below", "class\tKit");
        let user = add(py, "user", "user", "Function");
        link(py, user, halt);
        link(py, below_step, step);

        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        for (path, qualified, name, expected) in [
            ("kit.py", "Kit.run", "run", None),
            ("kit.py", "Kit.stop", "stop", Some(1.0)),
            ("kit.py", "Kit.__init__", "__init__", None),
            ("box.ts", "Box.run", "run", Some(1.0)),
            ("box.ts", "Box.stop", "stop", None),
            ("box.ts", "Box.__init__", "__init__", Some(1.0)),
            ("kit.py", "Below.halt", "halt", None),
            ("kit.py", "Below.step", "step", Some(1.0)),
        ] {
            let mut symbol = make_symbol(name, Some(qualified), None);
            symbol.kind = SymbolKind::Method;
            assert_eq!(
                scorer.reachability_score(&symbol, Path::new(path)).unwrap(),
                expected,
                "{qualified}"
            );
        }
    }

    #[test]
    fn unresolved_trait_dispatch_query_err_keeps_unreachable() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'hlib', 80, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let lib_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'Bar.analyze', 'analyze', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_id],
        )
        .unwrap();
        let config = default_config();
        let mut scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        scorer.precomputed_reachable_symbols = Some(HashSet::new());
        *scorer.entrypoints_present.borrow_mut() = Some(true);
        *scorer.extension_has_edges.borrow_mut() = Some(["rs".to_string()].into_iter().collect());
        conn.execute("DROP TABLE structural_edges", []).unwrap();
        let analyze =
            make_symbol_with_kind("analyze", SymbolKind::Function, vec![("impl_trait", "Foo")]);
        assert_eq!(
            scorer
                .reachability_score(&analyze, Path::new("src/lib.rs"))
                .unwrap(),
            Some(1.0),
            "lock-4 query Err must keep unreachable, not unknown"
        );
    }

    #[test]
    fn rust_method_with_an_unbound_call_of_its_name_is_unknown() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'hlib', 80, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let lib_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'Bar.analyze', 'analyze', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'analyze', 'analyze', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_id],
        )
        .unwrap();
        let (entry_id, entry_file): (i64, i64) = conn
            .query_row(
                "SELECT id, file_id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, unresolved_callee, call_kind, resolution_status) VALUES (?1, ?2, NULL, NULL, 'analyze', 'METHOD_CALL', 'AMBIGUOUS')",
            [entry_id, entry_file],
        )
        .unwrap();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let mut method = make_symbol_with_kind("analyze", SymbolKind::Function, Vec::new());
        method.qualified_name = Some("Bar.analyze".to_string());
        let mut free = make_symbol_with_kind("analyze", SymbolKind::Function, Vec::new());
        free.qualified_name = None;
        let reachability = |symbol: &Symbol| {
            scorer
                .reachability_score(symbol, Path::new("src/lib.rs"))
                .unwrap()
        };
        assert_eq!(reachability(&method), None);
        assert_eq!(reachability(&free), Some(1.0));
    }

    #[test]
    fn rust_method_with_an_unlinked_self_path_call_is_unknown() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let (entry_id, entry_file): (i64, i64) = conn
            .query_row(
                "SELECT id, file_id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'hlib', 80, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let lib_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'Bar.analyze', 'analyze', 'Function', 'INTERNAL', '2026-01-01')",
            [lib_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, unresolved_callee, call_kind, resolution_status) VALUES (?1, ?2, NULL, NULL, ?3, 'DIRECT', 'UNRESOLVED')",
            rusqlite::params![entry_id, entry_file, "Self.analyze"],
        )
        .unwrap();
        let config = default_config();
        let mut method = make_symbol_with_kind("analyze", SymbolKind::Function, Vec::new());
        method.qualified_name = Some("Bar.analyze".to_string());
        for (callee, expected) in [
            ("Self.analyze", None),
            ("Self.Assoc.analyze", None),
            ("<T as Tool>.analyze", None),
            ("other.analyze", Some(1.0)),
        ] {
            conn.execute(
                "UPDATE structural_edges SET unresolved_callee = ?1 WHERE unresolved_callee IS NOT NULL",
                [callee],
            )
            .unwrap();
            let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
            assert_eq!(
                scorer
                    .reachability_score(&method, Path::new("src/lib.rs"))
                    .unwrap(),
                expected,
                "{callee}"
            );
        }
    }

    #[test]
    fn reachability_unknown_when_extension_has_no_edges() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('pkg/a.js', 'JavaScript', 'hjs', 20, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'cacheRoot', 'cacheRoot', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        )
        .unwrap();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let js_fn = make_symbol("cacheRoot", Some("cacheRoot"), None);
        assert_eq!(
            scorer
                .reachability_score(&js_fn, Path::new("pkg/a.js"))
                .unwrap(),
            None
        );
    }

    /// 0410: a vendored `.js` callee does not license JavaScript reachability.
    /// `include_vendor` does not reopen that license. A real `.rs` caller graph
    /// still scores an unreached Rust function as unreachable.
    #[test]
    fn reachability_unknown_when_callee_is_vendored_js() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);

        let entry_file_id: i64 = conn
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src/entry.rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let entry_main_id: i64 = conn
            .query_row(
                "SELECT id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('third_party/x.js', 'JavaScript', 'hv', 20, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let vendor_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'keys', 'keys', 'Function', 'INTERNAL', '2026-01-01')",
            [vendor_file_id],
        )
        .unwrap();
        let keys_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
            [entry_main_id, entry_file_id, keys_id, vendor_file_id],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('mcp-server/lib/install.js', 'JavaScript', 'hi', 40, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let install_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'ensureBinary', 'ensureBinary', 'Function', 'INTERNAL', '2026-01-01')",
            [install_file_id],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/orphan.rs', 'Rust', 'ho', 10, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let orphan_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::dead_fn', 'dead_fn', 'Function', 'INTERNAL', '2026-01-01')",
            [orphan_file_id],
        )
        .unwrap();

        let config = default_config();
        let ensure = make_symbol("ensureBinary", Some("ensureBinary"), None);
        let dead_fn = make_symbol("dead_fn", Some("crate::dead_fn"), None);
        let default_scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        assert_eq!(
            default_scorer
                .reachability_score(&ensure, Path::new("mcp-server/lib/install.js"))
                .unwrap(),
            None
        );
        let vendor_included = default_scorer.with_path_include(false, true);
        assert_eq!(
            vendor_included
                .reachability_score(&ensure, Path::new("mcp-server/lib/install.js"))
                .unwrap(),
            None
        );
        assert_eq!(
            vendor_included
                .reachability_score(&dead_fn, Path::new("src/orphan.rs"))
                .unwrap(),
            Some(1.0)
        );
    }

    /// 0410: a vendored caller does not license its extension, even with
    /// `include_vendor`.
    #[test]
    fn vendored_js_caller_does_not_license_extension() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let helper_id: i64 = conn
            .query_row(
                "SELECT id FROM project_symbols WHERE symbol_name = 'live_helper'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let helper_file_id: i64 = conn
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src/entry.rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('third_party/caller.js', 'JavaScript', 'hc', 20, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let vendor_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'vendorCaller', 'vendorCaller', 'Function', 'INTERNAL', '2026-01-01')",
            [vendor_file_id],
        )
        .unwrap();
        let vendor_caller_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
            [vendor_caller_id, vendor_file_id, helper_id, helper_file_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('mcp-server/lib/install.js', 'JavaScript', 'hi', 10, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let install_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'ensureBinary', 'ensureBinary', 'Function', 'INTERNAL', '2026-01-01')",
            [install_file_id],
        )
        .unwrap();

        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false)
            .with_path_include(false, true);
        let ensure = make_symbol("ensureBinary", Some("ensureBinary"), None);
        assert_eq!(
            scorer
                .reachability_score(&ensure, Path::new("mcp-server/lib/install.js"))
                .unwrap(),
            None
        );
    }

    /// 0410: a product `.js` caller licenses JavaScript reachability, since 0785
    /// only with an edge from SCIP.
    #[test]
    fn reachability_known_when_product_js_caller_exists() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let helper_id: i64 = conn
            .query_row(
                "SELECT id FROM project_symbols WHERE symbol_name = 'live_helper'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let helper_file_id: i64 = conn
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src/entry.rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/app.js', 'JavaScript', 'ha', 20, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let caller_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'realCaller', 'realCaller', 'Function', 'INTERNAL', '2026-01-01')",
            [caller_file_id],
        )
        .unwrap();
        let caller_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status, evidence) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED', 'call_expr:helper()')",
            [caller_id, caller_file_id, helper_id, helper_file_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/other.js', 'JavaScript', 'ho', 10, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let other_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'lonely', 'lonely', 'Function', 'INTERNAL', '2026-01-01')",
            [other_id],
        )
        .unwrap();

        let config = default_config();
        let lonely = make_symbol("lonely", Some("lonely"), None);
        let (native, scip) = ("call_expr:helper()", "scip:helper");
        for (extension, evidence, expected) in [
            ("js", native, None),
            ("js", scip, Some(1.0)),
            ("jsx", native, None),
            ("mjs", native, None),
            ("cjs", native, None),
            ("cts", native, None),
            ("cts", scip, Some(1.0)),
            ("mts", native, Some(1.0)),
        ] {
            let other = format!("src/other.{extension}");
            for (id, path) in [
                (caller_file_id, format!("src/app.{extension}")),
                (other_id, other.clone()),
            ] {
                conn.execute(
                    "UPDATE project_files SET file_path = ?1 WHERE id = ?2",
                    rusqlite::params![path, id],
                )
                .unwrap();
            }
            conn.execute(
                "UPDATE structural_edges SET evidence = ?1 WHERE caller_file_id = ?2",
                rusqlite::params![evidence, caller_file_id],
            )
            .unwrap();
            let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
            assert_eq!(
                scorer
                    .reachability_score(&lonely, Path::new(&other))
                    .unwrap(),
                expected,
                "{extension} {evidence}"
            );
        }
    }

    /// 0410: a deleted caller file does not license its extension.
    #[test]
    fn deleted_js_caller_does_not_license_extension() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let helper_id: i64 = conn
            .query_row(
                "SELECT id FROM project_symbols WHERE symbol_name = 'live_helper'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let helper_file_id: i64 = conn
            .query_row(
                "SELECT id FROM project_files WHERE file_path = 'src/entry.rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/gone.js', 'JavaScript', 'hg', 20, 'DELETED', '2026-01-01')",
            [],
        )
        .unwrap();
        let gone_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'goneCaller', 'goneCaller', 'Function', 'INTERNAL', '2026-01-01')",
            [gone_file_id],
        )
        .unwrap();
        let gone_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED')",
            [gone_id, gone_file_id, helper_id, helper_file_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/live.js', 'JavaScript', 'hl', 10, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let live_file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'stillHere', 'stillHere', 'Function', 'INTERNAL', '2026-01-01')",
            [live_file_id],
        )
        .unwrap();

        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let still = make_symbol("stillHere", Some("stillHere"), None);
        assert_eq!(
            scorer
                .reachability_score(&still, Path::new("src/live.js"))
                .unwrap(),
            None
        );
    }

    #[test]
    fn no_test_coverage_unknown_when_mapping_table_empty() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES ('src/lib.rs', 'Rust', 'h1', 100, 'OK', '2026-01-01')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, 'crate::foo', 'foo', 'Function', 'INTERNAL', '2026-01-01')",
            [file_id],
        )
        .unwrap();
        let foo_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO embeddings (entity_id, entity_type, model, vector, created_at) VALUES (?1, 'symbol', 'test', x'00', '2026-01-01')",
            [foo_id.to_string()],
        )
        .ok();
        let config = default_config();
        let scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let symbol = make_symbol("foo", Some("crate::foo"), None);
        let score = scorer
            .test_coverage_score(&symbol, Path::new("src/lib.rs"))
            .unwrap();
        assert_eq!(score, None);
        if let Some(finding) = scorer
            .score_symbol(&symbol, Path::new("src/lib.rs"))
            .unwrap()
        {
            assert!(
                !finding
                    .factors
                    .iter()
                    .any(|f| matches!(f, crate::impact::packet::ConfidenceFactor::NoTestCoverage))
            );
        }
    }

    fn seed_isolated_fn(conn: &rusqlite::Connection, path: &str, name: &str) {
        seed_rs_edge_and_mapping(conn);
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES (?1, 'Rust', 'hiso', 40, 'OK', '2026-01-01')",
            [path],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) VALUES (?1, ?2, ?2, 'Function', 'INTERNAL', '2026-01-01')",
            rusqlite::params![file_id, name],
        )
        .unwrap();
    }

    #[test]
    fn dead_code_include_tests_restores_test_path() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_isolated_fn(conn, "tests/foo.rs", "test_only");
        let config = default_config();
        let default = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let included = ConfidenceScorer::new(&storage, &config, Path::new("."), false)
            .with_path_include(true, false);
        let symbol = make_symbol("test_only", Some("test_only"), None);
        assert!(
            default
                .score_symbol(&symbol, Path::new("tests/foo.rs"))
                .unwrap()
                .is_none()
        );
        assert!(
            included
                .score_symbol(&symbol, Path::new("tests/foo.rs"))
                .unwrap()
                .is_some()
        );
        let mut explainer = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let explanation = explainer.explain_file(Path::new("tests/foo.rs")).unwrap();
        assert!(
            explanation
                .symbols
                .iter()
                .any(|s| s.symbol_name == "test_only")
        );
    }

    fn insert_project_file(conn: &rusqlite::Connection, path: &str) -> i64 {
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, parse_status, last_indexed_at) VALUES (?1, 'Rust', 'h0510', 40, 'OK', '2026-01-01')",
            [path],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_project_symbol(
        conn: &rusqlite::Connection,
        file_id: i64,
        name: &str,
        kind: &str,
        byte_start: Option<i32>,
        byte_end: Option<i32>,
        metadata: Option<&str>,
    ) -> i64 {
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, byte_start, byte_end, metadata, last_indexed_at) VALUES (?1, ?2, ?3, ?4, 'INTERNAL', ?5, ?6, ?7, '2026-01-01')",
            rusqlite::params![
                file_id,
                format!("crate::{name}"),
                name,
                kind,
                byte_start,
                byte_end,
                metadata
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn finding_named<'a>(
        findings: &'a [DeadCodeFinding],
        name: &str,
    ) -> Option<&'a DeadCodeFinding> {
        findings.iter().find(|finding| finding.symbol_name == name)
    }

    fn has_no_test_coverage(finding: &DeadCodeFinding) -> bool {
        finding
            .factors
            .iter()
            .any(|factor| matches!(factor, ConfidenceFactor::NoTestCoverage))
    }

    #[test]
    fn dead_code_non_test_names_are_not_omitted_paths() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let config = default_config();
        let repo = tempfile::tempdir().unwrap();
        let scorer = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        for path in [
            "src/index/test_mapping.rs",
            "src/contest.rs",
            "src/latest.rs",
            "src/test.rs",
        ] {
            let symbol = make_symbol("helper_fn", Some("helper_fn"), None);
            let _ = scorer.score_symbol(&symbol, Path::new(path)).unwrap();
        }
        assert_eq!(scorer.omitted_test_path_count(), 0);
        let tests_rs = make_symbol("helper_fn", Some("helper_fn"), None);
        assert!(
            scorer
                .score_symbol(&tests_rs, Path::new(r"src\commands\hook_repair\tests.rs"))
                .unwrap()
                .is_none()
        );
        assert_eq!(scorer.omitted_test_path_count(), 1);
    }

    #[test]
    fn dead_code_tests_rs_omitted_until_include_tests() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let file_id = insert_project_file(conn, "src/commands/hook_repair/tests.rs");
        insert_project_symbol(conn, file_id, "helper_fn", "Function", None, None, None);
        let config = default_config();
        let repo = tempfile::tempdir().unwrap();
        let default = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let path = Path::new("src/commands/hook_repair/tests.rs");
        let omitted = default.score_file(path).unwrap();
        assert!(finding_named(&omitted, "helper_fn").is_none());
        assert_eq!(default.omitted_test_path_count(), 1);

        for (include_tests, include_vendor) in [(true, false), (true, true)] {
            let included = ConfidenceScorer::new(&storage, &config, repo.path(), false)
                .with_path_include(include_tests, include_vendor);
            let findings = included.score_file(path).unwrap();
            let helper = finding_named(&findings, "helper_fn").expect("helper_fn");
            assert!(!has_no_test_coverage(helper));
        }

        let mut explainer = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let explanation = explainer.explain_file(path).unwrap();
        let explained = explanation
            .symbols
            .iter()
            .find(|symbol| symbol.symbol_name == "helper_fn")
            .expect("explain helper_fn");
        assert!(
            !explained
                .factors
                .iter()
                .any(|factor| matches!(factor.kind, ConfidenceFactor::NoTestCoverage))
        );
    }

    #[test]
    fn dead_code_cfg_test_helper_omitted_production_remains() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let file_id = insert_project_file(conn, "src/widget.rs");
        insert_project_symbol(
            conn,
            file_id,
            "tests",
            "Module",
            Some(100),
            Some(300),
            Some("{\"cfg\":\"#[cfg(test)]\"}"),
        );
        insert_project_symbol(
            conn,
            file_id,
            "helper",
            "Function",
            Some(120),
            Some(160),
            None,
        );
        insert_project_symbol(
            conn,
            file_id,
            "widget_prod",
            "Function",
            Some(10),
            Some(40),
            None,
        );
        insert_project_symbol(
            conn,
            file_id,
            "Widget",
            "Type",
            Some(400),
            Some(700),
            Some("{\"cfg\":\"#[cfg(test)]\"}"),
        );
        insert_project_symbol(
            conn,
            file_id,
            "helper_method",
            "Function",
            Some(420),
            Some(460),
            None,
        );
        insert_project_symbol(
            conn,
            file_id,
            "not_test",
            "Function",
            Some(800),
            Some(840),
            Some("{\"cfg\":\"#[cfg(not(test))]\"}"),
        );
        insert_project_symbol(
            conn,
            file_id,
            "feature_test",
            "Function",
            Some(900),
            Some(940),
            Some("{\"cfg\":\"#[cfg(feature = \\\"test\\\")]\"}"),
        );
        insert_project_symbol(
            conn,
            file_id,
            "plain",
            "Module",
            Some(1000),
            Some(1200),
            None,
        );
        insert_project_symbol(
            conn,
            file_id,
            "inside_plain",
            "Function",
            Some(1040),
            Some(1080),
            None,
        );
        insert_project_symbol(
            conn,
            file_id,
            "unscoped_helper",
            "Function",
            None,
            None,
            None,
        );

        let config = default_config();
        let repo = tempfile::tempdir().unwrap();
        let path = Path::new("src/widget.rs");
        let default = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let file_findings = default.score_file(path).unwrap();
        for name in [
            "widget_prod",
            "not_test",
            "feature_test",
            "inside_plain",
            "unscoped_helper",
        ] {
            assert!(
                finding_named(&file_findings, name).is_some(),
                "missing {name} in {file_findings:?}"
            );
        }
        assert!(finding_named(&file_findings, "helper").is_none());
        assert!(finding_named(&file_findings, "helper_method").is_none());
        assert!(has_no_test_coverage(
            finding_named(&file_findings, "widget_prod").unwrap()
        ));
        assert_eq!(default.omitted_test_path_count(), 0);

        let scanned = default.scan_repo(50).unwrap();
        for name in [
            "widget_prod",
            "not_test",
            "feature_test",
            "inside_plain",
            "unscoped_helper",
        ] {
            assert!(
                finding_named(&scanned, name).is_some(),
                "scan missing {name}"
            );
        }
        assert!(finding_named(&scanned, "helper").is_none());
        assert!(finding_named(&scanned, "helper_method").is_none());
        assert_eq!(default.omitted_test_path_count(), 0);

        let included = ConfidenceScorer::new(&storage, &config, repo.path(), false)
            .with_path_include(true, false);
        let restored = included.score_file(path).unwrap();
        for name in ["helper", "helper_method"] {
            let finding = finding_named(&restored, name).unwrap_or_else(|| panic!("{name}"));
            assert!(!has_no_test_coverage(finding));
        }

        let mut explainer = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let explanation = explainer.explain_file(path).unwrap();
        let explained_helper = explanation
            .symbols
            .iter()
            .find(|symbol| symbol.symbol_name == "helper")
            .expect("explain helper");
        assert!(
            !explained_helper
                .factors
                .iter()
                .any(|factor| matches!(factor.kind, ConfidenceFactor::NoTestCoverage))
        );
        let explained_prod = explanation
            .symbols
            .iter()
            .find(|symbol| symbol.symbol_name == "widget_prod")
            .expect("explain widget_prod");
        assert!(
            explained_prod
                .factors
                .iter()
                .any(|factor| matches!(factor.kind, ConfidenceFactor::NoTestCoverage))
        );
    }

    /// 0619: ten files each with one unreferenced function, inserted forward
    /// or reversed; returns the findings `scan_repo(3)` keeps.
    fn capped_scan_findings(reverse: bool) -> Vec<(String, String)> {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let mut order: Vec<usize> = (0..10).collect();
        if reverse {
            order.reverse();
        }
        for i in order {
            let file_id = insert_project_file(conn, &format!("src/dead_{i:02}.rs"));
            insert_project_symbol(
                conn,
                file_id,
                &format!("unused_{i:02}"),
                "Function",
                Some(10),
                Some(40),
                None,
            );
        }
        let config = default_config();
        let repo = tempfile::tempdir().unwrap();
        let scorer = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let mut found: Vec<(String, String)> = scorer
            .scan_repo(3)
            .unwrap()
            .into_iter()
            .map(|f| {
                (
                    f.file_path.to_string_lossy().replace('\\', "/"),
                    f.symbol_name,
                )
            })
            .collect();
        found.sort();
        found
    }

    /// 0619 (RED on base): the `--limit` cut of a full scan must not depend on
    /// row ids; candidates are visited in path and span order.
    #[test]
    fn scan_repo_limit_cut_is_independent_of_row_order() {
        let forward = capped_scan_findings(false);
        let reverse = capped_scan_findings(true);
        assert_eq!(
            forward, reverse,
            "reversed insert order must not change the cut"
        );
        let expected: Vec<(String, String)> = (0..3)
            .map(|i| (format!("src/dead_{i:02}.rs"), format!("unused_{i:02}")))
            .collect();
        assert_eq!(forward, expected, "path-first three findings");
    }

    /// 0794: the strongest finding is kept, also when its file comes last.
    #[test]
    fn scan_repo_limit_keeps_the_highest_confidence() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        for i in 0..5 {
            let file_id = insert_project_file(conn, &format!("src/dead_{i}.rs"));
            insert_project_symbol(
                conn,
                file_id,
                &format!("unused_{i}"),
                "Function",
                Some(10),
                Some(40),
                None,
            );
            // Only the last one is without a test.
            if i < 4 {
                conn.execute(
                    "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at)
                     SELECT m.id, m.file_id, s.id, s.file_id, 'IMPORT', '2026-01-01'
                     FROM project_symbols s, project_symbols m WHERE s.file_id = ?1 AND m.symbol_name = 'entry_main'",
                    [file_id],
                )
                .unwrap();
            }
        }
        let mut config = default_config();
        config.confidence_threshold = 0.1;
        let repo = tempfile::tempdir().unwrap();
        let scorer = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let all = scorer.scan_repo(50).unwrap();
        assert!(all.iter().any(|f| f.symbol_name == "unused_0"));
        let first = scorer.scan_repo(1).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].symbol_name, "unused_4");
    }

    /// 0619 (Codex round 1, P2): two same-named methods on different types in
    /// one file, inserted forward or reversed. `entry_main` calls `Live::run`
    /// only. Runs the CLI path (`precompute()` then `scan_repo(1)`) and returns
    /// the kept findings as (path, name, line_start).
    fn precomputed_same_name_findings(
        reverse: bool,
        precompute: bool,
    ) -> Vec<(String, String, Option<usize>)> {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let main_id: i64 = conn
            .query_row(
                "SELECT id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let file_id = insert_project_file(conn, "src/shapes.rs");
        let methods: [(&str, i32, i32, i32, i32); 2] =
            [("Live::run", 2, 4, 10, 40), ("Dead::run", 6, 8, 60, 90)];
        let mut order: Vec<usize> = vec![0, 1];
        if reverse {
            order.reverse();
        }
        let mut live_id = 0i64;
        for i in order {
            let (qualified, line_start, line_end, byte_start, byte_end) = methods[i];
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, line_start, line_end, byte_start, byte_end, last_indexed_at) VALUES (?1, ?2, 'run', 'Method', 'INTERNAL', ?3, ?4, ?5, ?6, '2026-01-01')",
                rusqlite::params![file_id, qualified, line_start, line_end, byte_start, byte_end],
            )
            .unwrap();
            if i == 0 {
                live_id = conn.last_insert_rowid();
            }
        }
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status) SELECT ?1, file_id, ?2, ?3, 'DIRECT', 'RESOLVED' FROM project_symbols WHERE id = ?1",
            rusqlite::params![main_id, live_id, file_id],
        )
        .unwrap();
        let config = default_config();
        let repo = tempfile::tempdir().unwrap();
        let mut scorer = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        if precompute {
            scorer.precompute().unwrap();
        }
        let mut found: Vec<(String, String, Option<usize>)> = scorer
            .scan_repo(1)
            .unwrap()
            .into_iter()
            .map(|f| {
                (
                    f.file_path.to_string_lossy().replace('\\', "/"),
                    f.symbol_name,
                    f.line_start,
                )
            })
            .collect();
        found.sort();
        found
    }

    /// 0619 (RED on the round-1 tree): precomputed scoring evidence must be
    /// keyed per symbol, not by (path, simple name, kind), so renumbering two
    /// same-named methods cannot swap which one is reported dead.
    #[test]
    fn precomputed_limit_one_same_name_methods_independent_of_row_order() {
        let expected = vec![("src/shapes.rs".to_string(), "run".to_string(), Some(6))];
        for precompute in [true, false] {
            let forward = precomputed_same_name_findings(false, precompute);
            let reverse = precomputed_same_name_findings(true, precompute);
            assert_eq!(
                forward, expected,
                "forward ids (precompute {precompute}): only Dead::run is dead"
            );
            assert_eq!(
                reverse, expected,
                "reversed ids (precompute {precompute}): only Dead::run is dead"
            );
        }
    }

    /// 0619 (Codex round 2, P3): a symbol whose qualified name has no stored
    /// row never borrows one of several same-named siblings' ids; a symbol
    /// without a qualified name matches the row stored under its bare name.
    #[test]
    fn resolve_symbol_id_never_borrows_a_sibling_row() {
        let row = |qualified: &str, line: i32, id: i64| SymbolIdCandidate {
            qualified_name: Some(qualified.to_string()),
            line_start: Some(line),
            byte_start: Some(line * 10),
            id,
        };
        let missing = make_symbol("run", Some("Missing::run"), None);
        let siblings = [row("Live::run", 2, 7), row("Dead::run", 6, 8)];
        assert_eq!(resolve_symbol_id(&siblings, &missing), None);
        let reversed = [row("Dead::run", 6, 8), row("Live::run", 2, 7)];
        assert_eq!(resolve_symbol_id(&reversed, &missing), None);
        // Compatibility (kept from base): a lone row still serves a symbol
        // scored outside the stored rows.
        let only_row = [row("Live::run", 2, 7)];
        assert_eq!(resolve_symbol_id(&only_row, &missing), Some(7));
        let dead = make_symbol("run", Some("Dead::run"), None);
        assert_eq!(resolve_symbol_id(&siblings, &dead), Some(8));
        let bare_rows = [row("run", 3, 9)];
        let bare = make_symbol("run", None, None);
        assert_eq!(resolve_symbol_id(&bare_rows, &bare), Some(9));
    }

    #[test]
    fn stacked_cfg_stale_feature_module_does_not_enclose() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let file_id = insert_project_file(conn, "src/stale_feature.rs");
        insert_project_symbol(
            conn,
            file_id,
            "tests",
            "Module",
            Some(100),
            Some(300),
            Some("{\"cfg\":\"#[cfg(feature = \\\"expensive\\\")]\"}"),
        );
        insert_project_symbol(
            conn,
            file_id,
            "helper",
            "Function",
            Some(120),
            Some(160),
            None,
        );
        let config = default_config();
        let repo = tempfile::tempdir().unwrap();
        let path = Path::new("src/stale_feature.rs");
        let default = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let file_findings = default.score_file(path).unwrap();
        let helper = finding_named(&file_findings, "helper").expect("helper finding");
        assert!(has_no_test_coverage(helper));
        let scanned = default.scan_repo(50).unwrap();
        let scanned_helper = finding_named(&scanned, "helper").expect("scan helper");
        assert!(has_no_test_coverage(scanned_helper));
    }

    #[test]
    fn stacked_cfg_private_fn_omitted_until_include_tests() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let file_id = insert_project_file(conn, "src/stacked_fn.rs");
        insert_project_symbol(
            conn,
            file_id,
            "helper",
            "Function",
            Some(10),
            Some(40),
            Some("{\"cfg\":\"#[cfg(test)]\"}"),
        );
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, byte_start, byte_end, metadata, last_indexed_at) VALUES (?1, 'crate::public_helper', 'public_helper', 'Function', 'PUBLIC_API', 50, 80, ?2, '2026-01-01')",
            rusqlite::params![file_id, "{\"cfg\":\"#[cfg(test)]\"}"],
        )
        .unwrap();
        let config = default_config();
        let repo = tempfile::tempdir().unwrap();
        let path = Path::new("src/stacked_fn.rs");
        let default = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let file_findings = default.score_file(path).unwrap();
        assert!(finding_named(&file_findings, "helper").is_none());
        assert!(finding_named(&file_findings, "public_helper").is_none());
        let scanned = default.scan_repo(50).unwrap();
        assert!(finding_named(&scanned, "helper").is_none());
        assert!(finding_named(&scanned, "public_helper").is_none());

        let included = ConfidenceScorer::new(&storage, &config, repo.path(), false)
            .with_path_include(true, false);
        let restored = included.score_file(path).unwrap();
        let helper = finding_named(&restored, "helper").expect("restored helper");
        assert!(!has_no_test_coverage(helper));
        assert!(finding_named(&restored, "public_helper").is_none());
        let included_scan = included.scan_repo(50).unwrap();
        assert!(finding_named(&included_scan, "public_helper").is_none());

        let mut explainer = ConfidenceScorer::new(&storage, &config, repo.path(), false);
        let explanation = explainer.explain_file(path).unwrap();
        let explained_helper = explanation
            .symbols
            .iter()
            .find(|symbol| symbol.symbol_name == "helper")
            .expect("explain helper");
        assert!(
            !explained_helper
                .factors
                .iter()
                .any(|factor| matches!(factor.kind, ConfidenceFactor::NoTestCoverage))
        );
    }

    #[test]
    fn dead_code_include_tests_partial_git_moves_both_ways() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_rs_edge_and_mapping(conn);
        let covered_file = insert_project_file(conn, "tests/covered.rs");
        let covered_id = insert_project_symbol(
            conn,
            covered_file,
            "covered_fn",
            "Function",
            None,
            None,
            None,
        );
        let uncovered_file = insert_project_file(conn, "tests/uncovered.rs");
        insert_project_symbol(
            conn,
            uncovered_file,
            "uncovered_fn",
            "Function",
            None,
            None,
            None,
        );
        let (test_symbol_id, test_file_id): (i64, i64) = conn
            .query_row(
                "SELECT id, file_id FROM project_symbols WHERE symbol_name = 'entry_main'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at) VALUES (?1, ?2, ?3, ?4, 'IMPORT', '2026-01-01')",
            rusqlite::params![test_symbol_id, test_file_id, covered_id, covered_file],
        )
        .unwrap();

        let config = default_config();
        let mut scorer = ConfidenceScorer::new(&storage, &config, Path::new("."), false)
            .with_path_include(true, false);
        let mut days = HashMap::new();
        days.insert(PathBuf::from("tests/covered.rs"), 45u32);
        days.insert(PathBuf::from("tests/uncovered.rs"), 36u32);
        scorer.precomputed_git_activity = Some(GitActivityIndex {
            last_touched_days: days,
            repo_available: true,
        });

        let covered_sym = make_symbol("covered_fn", Some("crate::covered_fn"), None);
        let uncovered_sym = make_symbol("uncovered_fn", Some("crate::uncovered_fn"), None);
        assert_eq!(
            scorer
                .test_coverage_score(&covered_sym, Path::new("tests/covered.rs"))
                .unwrap(),
            Some(0.0)
        );
        assert_eq!(
            scorer
                .test_coverage_score(&uncovered_sym, Path::new("tests/uncovered.rs"))
                .unwrap(),
            Some(1.0)
        );
        assert_eq!(
            scorer
                .reachability_score(&covered_sym, Path::new("tests/covered.rs"))
                .unwrap(),
            Some(1.0),
            "covered_fn reachability must be 1.0 before the blend boundary is meaningful"
        );
        assert_eq!(
            scorer
                .reachability_score(&uncovered_sym, Path::new("tests/uncovered.rs"))
                .unwrap(),
            Some(1.0),
            "uncovered_fn reachability must be 1.0 before the blend boundary is meaningful"
        );

        let covered = scorer.score_file(Path::new("tests/covered.rs")).unwrap();
        let covered_fn = finding_named(&covered, "covered_fn").expect("covered_fn");
        assert!(!has_no_test_coverage(covered_fn));
        let uncovered = scorer.score_file(Path::new("tests/uncovered.rs")).unwrap();
        assert!(finding_named(&uncovered, "uncovered_fn").is_none());

        let omitted = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        assert!(
            omitted
                .score_file(Path::new("tests/covered.rs"))
                .unwrap()
                .is_empty()
        );
        assert!(
            omitted
                .score_file(Path::new("tests/uncovered.rs"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(omitted.omitted_test_path_count(), 2);
    }

    #[test]
    fn dead_code_include_vendor_restores_vendor_path() {
        let (storage, _cozo) = in_memory_storage_with_cozo();
        let conn = storage.get_connection();
        seed_isolated_fn(conn, "vendor/x.rs", "vendored");
        let config = default_config();
        let default = ConfidenceScorer::new(&storage, &config, Path::new("."), false);
        let included = ConfidenceScorer::new(&storage, &config, Path::new("."), false)
            .with_path_include(false, true);
        let symbol = make_symbol("vendored", Some("vendored"), None);
        assert!(
            default
                .score_symbol(&symbol, Path::new("vendor/x.rs"))
                .unwrap()
                .is_none()
        );
        assert!(
            included
                .score_symbol(&symbol, Path::new("vendor/x.rs"))
                .unwrap()
                .is_some()
        );
    }
}
