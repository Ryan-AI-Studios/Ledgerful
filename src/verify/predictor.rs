use crate::impact::enrichment::blast::{Seed, resolve_seeds};
use crate::impact::enrichment::coupling::{apply_temporal_presentation, short_history_note};
use crate::impact::packet::{ImpactPacket, SymbolChange, primary_changes};
use crate::impact::temporal::TouchedPaths;
use crate::index::unnamed_tests;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use crate::state::storage::packets::{PREDICTOR_SNAPSHOT_HISTORY_CAP, PacketHistory};
use crate::verify::engine::VerificationContext;
use crate::verify::predict::{
    PredictionResult, Predictor, StructuralCallData, TEMPORAL_MISSING_WARNING, TestMappingData,
    enrich_with_semantic,
};
use crate::verify::semantic_predictor;
use miette::Result;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use std::path::{Path, PathBuf};
use tracing::{debug, warn};

/// Human output prints the warnings of the context, so a log line would say
/// them twice. Machine output does not print them.
pub(crate) fn log_unprinted(machine: bool, warning: &str) {
    if machine {
        warn!("{warning}");
    } else {
        debug!("{warning}");
    }
}

/// Optional verify-prediction embed budget (0285). Must not be 6s — TCP-open
/// HTTP-dead would hang `embed_long_text` on a down backend.
const OPTIONAL_PREDICT_EMBED_TIMEOUT_SECS: u64 = 1;

pub struct OutcomePredictor;

impl OutcomePredictor {
    pub fn predict(ctx: &mut VerificationContext) -> Result<PredictionResult> {
        if ctx.no_predict {
            return Ok(PredictionResult::default());
        }

        // Scope the mutable borrow of packet
        let temporal_known = {
            let packet = match &mut ctx.packet {
                Some(p) => p,
                None => return Ok(PredictionResult::default()),
            };

            if packet.changes.is_empty() {
                return Ok(PredictionResult::default());
            }

            Self::recompute_temporal_if_missing(
                packet,
                &ctx.current_dir,
                &ctx.layout,
                &mut ctx.warnings,
                ctx.suppress_human_output,
            )
        };

        let history = match &ctx.storage {
            Some(storage) => match storage.get_recent_packets(PREDICTOR_SNAPSHOT_HISTORY_CAP) {
                Ok(PacketHistory {
                    packets,
                    truncated,
                    total_count,
                }) => {
                    if truncated {
                        ctx.add_warning(format!(
                            "packet history truncated to {N} of {M} snapshots",
                            N = PREDICTOR_SNAPSHOT_HISTORY_CAP,
                            M = total_count,
                        ));
                    }
                    packets
                }
                Err(err) => {
                    let warning = format!(
                        "Historical prediction degraded: failed to load packet history: {err}"
                    );
                    log_unprinted(ctx.suppress_human_output, &warning);
                    ctx.add_warning(warning);
                    Vec::new()
                }
            },
            None => Vec::new(),
        };

        // Performance fix (CG-F7): We no longer scan all files in the workspace dynamically
        // via `scan_current_imports` because parsing the entire tree synchronously on every
        // `verify --dry-run` is an unbounded O(N) operation (140+ CPU seconds on large repos).
        // Structural impact is primarily handled via the `structural_edges` DB (call_data).
        let current_imports = BTreeMap::new();

        let Some(packet) = ctx.packet.clone() else {
            return Ok(PredictionResult::default());
        };

        let (call_data, test_mapping_data) = match &ctx.storage {
            Some(storage) => Self::fetch_index_data(
                &packet,
                storage,
                &mut ctx.warnings,
                ctx.suppress_human_output,
            ),
            None => Default::default(),
        };

        let mut prediction = Predictor::predict_with_test_mappings(
            &packet,
            &history,
            &current_imports,
            &call_data,
            &test_mapping_data,
        );

        if temporal_known {
            prediction
                .warnings
                .retain(|warning| warning != TEMPORAL_MISSING_WARNING);
        }

        for warning in &prediction.warnings {
            log_unprinted(ctx.suppress_human_output, warning);
            ctx.add_warning(warning.clone());
        }

        // Semantic prediction enrichment
        let semantic_weight = ctx.config.verify.semantic_weight;
        // 0614 D2: name the offline refusal that skips both optional embed
        // enrichments below (one warning; response shape unchanged).
        if semantic_weight > 0.0
            && ctx.storage.is_some()
            && !semantic_predictor::build_diff_text(&packet).is_empty()
            && let Some(reason) =
                crate::embed::client::optional_embed_offline_reason(&ctx.config.local_model)
        {
            let warning = format!("Semantic and CI prediction skipped: {reason}");
            log_unprinted(ctx.suppress_human_output, &warning);
            ctx.add_warning(warning);
        }
        if semantic_weight > 0.0
            && let Some(storage) = &ctx.storage
        {
            let diff_text = semantic_predictor::build_diff_text(&packet);
            let mut embed_config = ctx.config.local_model.clone();
            // Optional prediction must not use a 6s ureq budget (0285).
            embed_config.timeout_secs = OPTIONAL_PREDICT_EMBED_TIMEOUT_SECS;
            let conn = storage.get_connection();
            let history_count = crate::verify::predict::count_history_rows(conn).unwrap_or(0);

            if !crate::embed::client::optional_embed_tcp_down(&embed_config)
                && !diff_text.is_empty()
            {
                let mut semantic_warnings = Vec::new();
                use crate::verify::predict::SEMANTIC_COLD_START_THRESHOLD;
                let cold_start = history_count < SEMANTIC_COLD_START_THRESHOLD;
                if cold_start {
                    let msg = format!(
                        "Semantic prediction: warming up ({history_count}/{SEMANTIC_COLD_START_THRESHOLD} history records)"
                    );
                    log_unprinted(ctx.suppress_human_output, &msg);
                    semantic_warnings.push(msg);
                }

                if !cold_start {
                    match semantic_predictor::query_similar_outcomes(
                        conn,
                        &embed_config,
                        &diff_text,
                        30,
                    ) {
                        Ok(similar_outcomes) => {
                            let semantic_scores =
                                semantic_predictor::compute_semantic_scores(&similar_outcomes);
                            prediction = enrich_with_semantic(
                                prediction,
                                &semantic_scores,
                                semantic_weight,
                                &similar_outcomes,
                                history_count,
                            );
                        }
                        Err(e) => {
                            let warning = format!(
                                "Semantic prediction degraded: failed to query outcomes: {}",
                                e
                            );
                            log_unprinted(ctx.suppress_human_output, &warning);
                            semantic_warnings.push(warning);
                        }
                    }
                }
                for w in semantic_warnings {
                    ctx.add_warning(w);
                }
            }
        }

        // CI prediction enrichment
        if semantic_weight > 0.0
            && let Some(storage) = &ctx.storage
        {
            let diff_text = semantic_predictor::build_diff_text(&packet);
            let mut embed_config = ctx.config.local_model.clone();
            embed_config.timeout_secs = OPTIONAL_PREDICT_EMBED_TIMEOUT_SECS;

            if !crate::embed::client::optional_embed_tcp_down(&embed_config)
                && !diff_text.is_empty()
            {
                let conn = storage.get_connection();
                match crate::verify::ci_predictor::query_similar_ci_outcomes(
                    conn,
                    &embed_config,
                    &diff_text,
                    10,
                ) {
                    Ok(similar_ci) => {
                        // Human table/println! must not run under machine mode
                        // (`verify --json` sets suppress_human_output) — 0093 F1.
                        if !similar_ci.is_empty() && !ctx.suppress_human_output {
                            crate::output::verification::VerificationReporter::print_ci_predictions(
                                &similar_ci,
                                ctx.explain,
                                &embed_config,
                                &diff_text,
                            );
                        }
                    }
                    Err(e) => warn!("CI prediction failed: {e}"),
                }
            }
        }

        if ctx.explain && !prediction.explain_lines.is_empty() && !ctx.suppress_human_output {
            for line in &prediction.explain_lines {
                println!("{line}");
            }
        }

        Ok(prediction)
    }

    /// Reads the history again when no pair of the packet applies to its change.
    /// True when the general "temporal data is missing" warning has nothing to
    /// add: the pairs are known (also when none applies), or the history is too
    /// short and a note says so.
    fn recompute_temporal_if_missing(
        packet: &mut ImpactPacket,
        current_dir: &Path,
        layout: &Layout,
        warnings: &mut Vec<String>,
        machine: bool,
    ) -> bool {
        let touched = TouchedPaths::of(&packet.changes);
        if packet.changes.is_empty()
            || packet
                .temporal_couplings
                .iter()
                .any(|pair| touched.applies(pair))
        {
            return true;
        }

        let repo = match crate::git::repo::open_repo(current_dir) {
            Ok(repo) => repo,
            Err(err) => {
                let warning =
                    format!("Temporal prediction degraded: failed to open repository: {err}");
                log_unprinted(machine, &warning);
                warnings.push(warning);
                return false;
            }
        };

        let config = match crate::config::load::load_config(layout) {
            Ok(config) => config,
            Err(err) => {
                let warning = format!("Temporal prediction degraded: failed to load config: {err}");
                log_unprinted(machine, &warning);
                warnings.push(warning);
                return false;
            }
        };

        let provider = crate::impact::temporal::GixHistoryProvider::new(&repo);
        let engine = crate::impact::temporal::TemporalEngine::new(provider, config.temporal);

        match engine.calculate_couplings() {
            Ok(couplings) => {
                // The same choice as in an impact report, limit included.
                let (pairs, _, _) = apply_temporal_presentation(
                    couplings,
                    Vec::new(),
                    &[],
                    &packet.changes,
                    &packet.path_mode,
                    config.coverage.max_coupling_pairs,
                );
                packet.temporal_couplings = pairs;
                true
            }
            // A young project, not a failure. The note replaces the general
            // "temporal data is missing" warning, which would say it again.
            Err(crate::git::GitError::InsufficientHistory { found, required }) => {
                warnings.push(short_history_note(found, required));
                true
            }
            Err(err) => {
                let warning = format!("Temporal prediction degraded: {err}");
                log_unprinted(machine, &warning);
                warnings.push(warning);
                false
            }
        }
    }

    /// Callers and covering tests of the changed symbols. Both start from the
    /// index rows of those symbols: many symbols share a name like `new`.
    fn fetch_index_data(
        packet: &ImpactPacket,
        storage: &StorageManager,
        warnings: &mut Vec<String>,
        machine: bool,
    ) -> (StructuralCallData, TestMappingData) {
        let names: BTreeSet<&str> = packet
            .changes
            .iter()
            .filter_map(|f| f.symbols.as_ref())
            .flatten()
            .filter(|s| s.is_indexed())
            .map(|s| s.name.as_str())
            .collect();
        if names.is_empty() {
            return Default::default();
        }

        // A missing or empty table has nothing to predict from.
        let conn = storage.get_connection();
        let has_rows = |sql: &str| conn.query_row(sql, [], |_| Ok(())).is_ok();
        let has_edges = has_rows("SELECT 1 FROM structural_edges LIMIT 1");
        let has_mappings = has_rows("SELECT 1 FROM test_mapping LIMIT 1")
            || unnamed_tests::any(conn).unwrap_or(false);
        if !has_edges && !has_mappings {
            return Default::default();
        }

        let mut degraded = |what: &str, err: String| {
            let warning = format!("{what} prediction degraded: {err}");
            log_unprinted(machine, &warning);
            warnings.push(warning);
        };

        let seeds = match resolve_seeds(packet, conn) {
            Ok(seeds) => seeds,
            Err(err) => {
                degraded("Index-based", err.to_string());
                return Default::default();
            }
        };

        let mut call_data = StructuralCallData::default();
        if has_edges {
            match Self::fetch_structural_call_data(conn, &names, &seeds) {
                Ok(data) => call_data = data,
                Err(err) => degraded("Call graph", err.to_string()),
            }
        }

        let mut test_mapping_data = TestMappingData::default();
        if has_mappings {
            match Self::fetch_test_mapping_data(conn, &seeds) {
                Ok(data) => test_mapping_data = data,
                Err(err) => degraded("Test mapping", err.to_string()),
            }
        }

        // Nothing in the index can call a symbol of a new file yet.
        let known_before = primary_changes(&packet.changes).iter().any(|file| {
            file.status != "Added" && file.symbols.iter().flatten().any(|s| s.is_indexed())
        });
        if seeds.is_empty() && known_before {
            let warning =
                "Index-based prediction is incomplete: no changed symbol is bound to the index"
                    .to_string();
            log_unprinted(machine, &warning);
            warnings.push(warning);
        }
        (call_data, test_mapping_data)
    }

    fn fetch_structural_call_data(
        conn: &Connection,
        names: &BTreeSet<&str>,
        seeds: &[Seed],
    ) -> rusqlite::Result<StructuralCallData> {
        fn caller(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String)> {
            Ok((row.get(0)?, row.get(1)?))
        }

        let mut resolved = conn.prepare(
            "SELECT pf_caller.file_path, ps_caller.symbol_name
             FROM structural_edges se
             JOIN project_symbols ps_caller ON se.caller_symbol_id = ps_caller.id
             JOIN project_files pf_caller ON se.caller_file_id = pf_caller.id
             WHERE se.callee_symbol_id = ?1",
        )?;
        let mut name_only = conn.prepare(
            "SELECT pf_caller.file_path, ps_caller.symbol_name
             FROM structural_edges se
             JOIN project_symbols ps_caller ON se.caller_symbol_id = ps_caller.id
             JOIN project_files pf_caller ON se.caller_file_id = pf_caller.id
             WHERE se.unresolved_callee = ?1",
        )?;
        let mut holders = conn.prepare("SELECT id FROM project_symbols WHERE symbol_name = ?1")?;

        // A class of which only functions changed: who makes an object of it is not
        // touched, and the callers of those functions are found for themselves (0899).
        let mut is_class =
            conn.prepare("SELECT symbol_kind = 'Class' FROM project_symbols WHERE id = ?1")?;
        let mut left_alone = HashSet::new();
        for seed in seeds {
            if seed.change == Some(SymbolChange::Unchanged)
                && is_class.query_row([seed.symbol_id], |row| row.get(0))?
            {
                left_alone.insert(seed.symbol_id);
            }
        }
        let names_left_alone: HashSet<&str> = names
            .iter()
            .copied()
            .filter(|&name| {
                let mut named = seeds.iter().filter(|seed| seed.name == name).peekable();
                named.peek().is_some() && named.all(|seed| left_alone.contains(&seed.symbol_id))
            })
            .collect();

        let mut callers = Vec::new();
        let mut seen: HashSet<(String, String, String)> = HashSet::new();
        for seed in seeds {
            if left_alone.contains(&seed.symbol_id) {
                continue;
            }
            for row in resolved.query_map([seed.symbol_id], caller)?.flatten() {
                seen.insert((row.0.clone(), row.1.clone(), seed.name.clone()));
                callers.push((PathBuf::from(row.0), row.1, seed.name.clone()));
            }
        }

        // A call without a target has only a name. Use it only when every symbol
        // with that name is a changed one, or the index has none. The rest is
        // only logged: it is there in almost every change.
        let changed_ids: HashSet<i64> = seeds.iter().map(|seed| seed.symbol_id).collect();
        let mut shared = Vec::new();
        for &name in names
            .iter()
            .filter(|&&name| !names_left_alone.contains(name))
        {
            let rows: Vec<(String, String)> =
                name_only.query_map([name], caller)?.flatten().collect();
            if rows.is_empty() {
                continue;
            }
            let ids = holders
                .query_map([name], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let usable = ids.iter().all(|id| changed_ids.contains(id));
            let mut left_out = false;
            for (path, symbol) in rows {
                let key = (path.clone(), symbol.clone(), name.to_string());
                if usable {
                    if seen.insert(key) {
                        callers.push((PathBuf::from(path), symbol, name.to_string()));
                    }
                } else if !seen.contains(&key) {
                    left_out = true;
                }
            }
            if left_out {
                shared.push(name.to_string());
            }
        }

        if !shared.is_empty() {
            debug!(
                "calls known only by name not used, the name can also mean an unchanged symbol: {}",
                shared.join(", ")
            );
        }
        Ok(StructuralCallData { callers })
    }

    fn fetch_test_mapping_data(
        conn: &Connection,
        seeds: &[Seed],
    ) -> rusqlite::Result<TestMappingData> {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT pf_test.file_path, ps_test.symbol_name
             FROM test_mapping tm
             JOIN project_symbols ps_test ON tm.test_symbol_id = ps_test.id
             JOIN project_files pf_test ON tm.test_file_id = pf_test.id
             WHERE tm.tested_symbol_id = ?1",
        )?;

        let mut mappings: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for seed in seeds {
            let rows = stmt.query_map([seed.symbol_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows.flatten() {
                mappings.entry(row.0).or_default().insert(row.1);
            }
        }

        // These links name no test; only the file is predicted.
        let seed_ids: Vec<i64> = seeds.iter().map(|seed| seed.symbol_id).collect();
        for link in unnamed_tests::by_symbols(conn, &seed_ids)? {
            mappings.entry(link.test_file).or_default();
        }

        Ok(TestMappingData { mappings })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;
    use crate::impact::packet::{
        ChangedFile, FileBasis, PreviousContent, SymbolComparison, TemporalCoupling, symbol_id,
    };
    use crate::index::symbols::{Symbol, SymbolKind};
    use crate::state::storage::connection::in_memory_storage;
    use std::path::PathBuf;

    fn packet_with_change() -> ImpactPacket {
        ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from("src/a.rs"),
                status: "Modified".to_string(),
                ..Default::default()
            }],
            temporal_couplings: vec![TemporalCoupling {
                file_a: PathBuf::from("src/a.rs"),
                file_b: PathBuf::from("src/b.rs"),
                score: 0.9,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_script_test_is_predicted_by_its_file() {
        let storage = in_memory_storage();
        let conn = storage.get_connection();
        crate::index::unnamed_tests::fixture::files(conn);
        crate::index::unnamed_tests::fixture::uses(conn, 2, 1);
        let seeds = [Seed {
            change: None,
            symbol_id: 1,
            name: "f".to_string(),
            file_path: "src/a.ts".to_string(),
            qualified_name: None,
        }];

        let data = OutcomePredictor::fetch_test_mapping_data(conn, &seeds).unwrap();

        let files: Vec<&str> = data.mappings.keys().map(String::as_str).collect();
        assert_eq!(files, ["tests/a.test.ts"]);
        assert!(data.mappings.values().all(BTreeSet::is_empty));
    }

    #[test]
    fn history_read_again_follows_the_direction_of_a_pair() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        git(&["init"]);
        git(&["config", "user.email", "test@test.com"]);
        git(&["config", "user.name", "Test User"]);
        git(&["config", "commit.gpgsign", "false"]);
        // The hub and the changelog change always, the small file at times.
        for n in 0..24 {
            for name in ["hub.rs", "CHANGELOG.md"] {
                std::fs::write(root.join(name), format!("// {n}\n")).unwrap();
            }
            if n % 4 == 0 {
                std::fs::write(root.join("small.rs"), format!("// {n}\n")).unwrap();
            }
            git(&["add", "-A"]);
            git(&["commit", "-m", "change"]);
        }

        let about_another_file = TemporalCoupling {
            file_a: PathBuf::from("small.rs"),
            file_b: PathBuf::from("hub.rs"),
            score: 1.0,
        };
        let cases: [(&str, Vec<TemporalCoupling>, &[&str]); 4] = [
            ("hub.rs", vec![], &[]),
            // Saved by an older version.
            ("hub.rs", vec![about_another_file.clone()], &[]),
            ("small.rs", vec![], &["hub.rs"]),
            ("small.rs", vec![about_another_file], &["hub.rs"]),
        ];
        for (changed, saved, expected) in cases {
            let mut ctx = predict_ctx(in_memory_storage());
            ctx.current_dir = root.to_path_buf();
            let packet = ctx.packet.as_mut().unwrap();
            packet.changes[0].path = PathBuf::from(changed);
            packet.temporal_couplings = saved;
            let prediction = OutcomePredictor::predict(&mut ctx).unwrap();
            let files: Vec<_> = prediction
                .files
                .iter()
                .map(|file| file.path.to_str().unwrap())
                .collect();
            assert_eq!(files, expected, "{changed}");
            assert!(
                ctx.warnings.iter().all(|w| !w.contains("emporal")),
                "{changed}: {:?}",
                ctx.warnings
            );
        }
    }

    fn predict_ctx(storage: StorageManager) -> VerificationContext {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        VerificationContext {
            layout: Layout::new(root),
            current_dir: tmp.path().to_path_buf(),
            config: Config::default(),
            packet: Some(packet_with_change()),
            storage: Some(storage),
            no_predict: false,
            explain: false,
            health: false,
            warnings: Vec::new(),
            suppress_human_output: true,
            verbose: false,
            no_checks: None,
            coverage: None,
        }
    }

    fn is_truncate_warning(warning: &str) -> bool {
        warning.contains("packet history truncated")
    }

    fn add_symbol(conn: &Connection, path: &str, name: &str, qualified_name: &str) -> i64 {
        conn.execute(
            "INSERT OR IGNORE INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, 'Rust', 'h', 1, '2026-01-01T00:00:00Z')",
            [path],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
             SELECT id, ?2, ?3, 'Function', '2026-01-01T00:00:00Z'
             FROM project_files WHERE file_path = ?1",
            [path, qualified_name, name],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn add_call(conn: &Connection, caller: i64, callee: i64) {
        conn.execute(
            "INSERT INTO structural_edges
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id)
             SELECT a.id, a.file_id, b.id, b.file_id
             FROM project_symbols a, project_symbols b WHERE a.id = ?1 AND b.id = ?2",
            [caller, callee],
        )
        .unwrap();
    }

    fn add_name_only_call(conn: &Connection, caller: i64, name: &str) {
        conn.execute(
            "INSERT INTO structural_edges
             (caller_symbol_id, caller_file_id, unresolved_callee, resolution_status)
             SELECT id, file_id, ?2, 'AMBIGUOUS' FROM project_symbols WHERE id = ?1",
            rusqlite::params![caller, name],
        )
        .unwrap();
    }

    fn add_test_of(conn: &Connection, test: i64, tested: i64) {
        conn.execute(
            "INSERT INTO test_mapping
             (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, last_indexed_at)
             SELECT a.id, a.file_id, b.id, b.file_id, '2026-01-01T00:00:00Z'
             FROM project_symbols a, project_symbols b WHERE a.id = ?1 AND b.id = ?2",
            [test, tested],
        )
        .unwrap();
    }

    fn packet_with_symbol(name: &str, qualified_name: Option<&str>) -> ImpactPacket {
        let mut packet = packet_with_change();
        packet.changes[0].symbols = Some(vec![Symbol {
            name: name.into(),
            kind: SymbolKind::Function,
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: qualified_name.map(str::to_string),
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: BTreeMap::new(),
        }]);
        packet
    }

    /// Caller files, test files and warnings.
    fn index_data(
        storage: &StorageManager,
        packet: &ImpactPacket,
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        let mut warnings = Vec::new();
        let (calls, tests) =
            OutcomePredictor::fetch_index_data(packet, storage, &mut warnings, false);
        let callers = calls
            .callers
            .iter()
            .map(|(path, _, _)| path.to_string_lossy().into_owned())
            .collect();
        (callers, tests.mappings.into_keys().collect(), warnings)
    }

    /// `src/a.rs` and `src/other.rs` each have the symbol, a caller and a test.
    fn same_name_twice(name: &str, qualified_name: &str) -> StorageManager {
        let storage = in_memory_storage();
        let conn = storage.get_connection();
        for (path, caller, test) in [
            ("src/a.rs", "src/use_a.rs", "tests/a.rs"),
            ("src/other.rs", "src/use_other.rs", "tests/other.rs"),
        ] {
            let symbol = add_symbol(conn, path, name, qualified_name);
            add_call(conn, add_symbol(conn, caller, "run", "run"), symbol);
            add_test_of(conn, add_symbol(conn, test, "check", "check"), symbol);
        }
        storage
    }

    #[test]
    fn shared_method_name_brings_only_the_changed_files_callers_and_tests() {
        let storage = same_name_twice("new", "DirGuard.new");
        let packet = packet_with_symbol("new", Some("DirGuard.new"));
        let (callers, tests, warnings) = index_data(&storage, &packet);
        assert_eq!(callers, ["src/use_a.rs"]);
        assert_eq!(tests, ["tests/a.rs"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// Who makes an object is asked only when the own part of the class changed
    /// (0899).
    #[test]
    fn an_edit_of_a_method_does_not_ask_who_makes_the_class() {
        let storage = same_name_twice("Kit", "Kit");
        let conn = storage.get_connection();
        conn.execute(
            "UPDATE project_symbols SET symbol_kind = 'Class' WHERE symbol_name = 'Kit'",
            [],
        )
        .unwrap();
        let mut packet = packet_with_symbol("Kit", Some("Kit"));
        packet.changes[0].symbols.as_mut().unwrap()[0].kind = SymbolKind::Class;
        assert_eq!(index_data(&storage, &packet).0, ["src/use_a.rs"]);

        let id = symbol_id(&packet.changes[0].symbols.as_ref().unwrap()[0]);
        let mut comparison = SymbolComparison::default();
        comparison
            .symbol_changes
            .insert(id.clone(), SymbolChange::Modified);
        comparison.only_members_changed.insert(id);
        packet.change_basis.files = Some(BTreeMap::from([(
            packet.changes[0].path.clone(),
            FileBasis {
                previous: PreviousContent::Unknown,
                other_on_disk: false,
                previous_symbols: None,
                comparison,
            },
        )]));
        let (callers, tests, warnings) = index_data(&storage, &packet);
        assert!(callers.is_empty(), "{callers:?}");
        assert_eq!(tests, ["tests/a.rs"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn shared_free_function_name_drops_name_only_calls() {
        let storage = same_name_twice("text", "text");
        let conn = storage.get_connection();
        let third = add_symbol(conn, "src/third.rs", "run", "run");
        add_name_only_call(conn, third, "text");

        let (callers, tests, warnings) = index_data(&storage, &packet_with_symbol("text", None));
        assert_eq!(callers, ["src/use_a.rs"]);
        assert_eq!(tests, ["tests/a.rs"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn name_only_call_is_used_when_the_name_has_no_other_meaning() {
        let storage = in_memory_storage();
        let conn = storage.get_connection();
        let user = add_symbol(conn, "src/user.rs", "run", "run");
        add_name_only_call(conn, user, "text");

        // The index has no `text` yet.
        let packet = packet_with_symbol("text", None);
        let (callers, _, warnings) = index_data(&storage, &packet);
        assert_eq!(callers, ["src/user.rs"]);
        assert!(
            warnings.iter().any(|w| w.contains("no changed symbol")),
            "{warnings:?}"
        );

        // A new file is not in the index yet; that is no gap.
        let mut added = packet.clone();
        added.changes[0].status = "Added".into();
        // Staged, then edited again: the path is there twice.
        added.changes.push(packet.changes[0].clone());
        assert!(index_data(&storage, &added).2.is_empty());

        // The only `text` is the changed one.
        add_symbol(conn, "src/a.rs", "text", "text");
        let (callers, _, warnings) = index_data(&storage, &packet);
        assert_eq!(callers, ["src/user.rs"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn optional_predict_embed_timeout_is_one_second() {
        assert_eq!(OPTIONAL_PREDICT_EMBED_TIMEOUT_SECS, 1);
    }

    #[test]
    fn predictor_packet_history_two_snapshots_no_truncate_warning() {
        let storage = in_memory_storage();
        storage
            .save_packet(&ImpactPacket {
                head_hash: Some("h0".to_string()),
                ..Default::default()
            })
            .unwrap();
        storage
            .save_packet(&ImpactPacket {
                head_hash: Some("h1".to_string()),
                ..Default::default()
            })
            .unwrap();

        let mut ctx = predict_ctx(storage);
        OutcomePredictor::predict(&mut ctx).unwrap();
        assert!(
            ctx.warnings.iter().all(|w| !is_truncate_warning(w)),
            "unexpected truncation warning(s): {:?}",
            ctx.warnings
        );
    }

    #[test]
    fn predictor_packet_history_sixty_five_snapshots_emits_truncate_warning() {
        let storage = in_memory_storage();
        for i in 0..65 {
            storage
                .save_packet(&ImpactPacket {
                    head_hash: Some(format!("h{i}")),
                    ..Default::default()
                })
                .unwrap();
        }

        let mut ctx = predict_ctx(storage);
        OutcomePredictor::predict(&mut ctx).unwrap();
        let expected = format!(
            "packet history truncated to {N} of {M} snapshots",
            N = PREDICTOR_SNAPSHOT_HISTORY_CAP,
            M = 65
        );
        assert!(
            ctx.warnings.iter().any(|w| w == &expected),
            "missing exact truncation warning {expected:?} in {:?}",
            ctx.warnings
        );
    }

    #[test]
    fn predictor_storage_some_packet_none_returns_default_without_panic() {
        let storage = in_memory_storage();
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let mut ctx = VerificationContext {
            layout: Layout::new(root),
            current_dir: tmp.path().to_path_buf(),
            config: Config::default(),
            packet: None,
            storage: Some(storage),
            no_predict: false,
            explain: false,
            health: false,
            warnings: Vec::new(),
            suppress_human_output: true,
            verbose: false,
            no_checks: None,
            coverage: None,
        };
        let result = OutcomePredictor::predict(&mut ctx).unwrap();
        assert!(result.files.is_empty());
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn predictor_packet_history_load_err_degraded_without_truncate_warning() {
        let storage = in_memory_storage();
        storage
            .get_connection()
            .execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE snapshots;")
            .unwrap();

        let mut ctx = predict_ctx(storage);
        OutcomePredictor::predict(&mut ctx).unwrap();
        assert!(
            ctx.warnings
                .iter()
                .any(|w| w.contains("Historical prediction degraded")),
            "missing degraded warning in {:?}",
            ctx.warnings
        );
        assert!(
            ctx.warnings.iter().all(|w| !is_truncate_warning(w)),
            "truncation warning must not fire on load error: {:?}",
            ctx.warnings
        );
    }
}

/// 0614 review R1 (P2): optional prediction skipped by the D2 offline refusal
/// names the reason in the existing verify warnings.
#[cfg(test)]
mod no_network_d2_tests {
    use super::*;
    use crate::config::model::Config;
    use crate::impact::packet::ChangedFile;
    use crate::state::storage::connection::in_memory_storage;
    use crate::test_support::conn_probe::ConnProbe;
    use serial_test::serial;
    use std::path::PathBuf;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    fn ctx_with_embed(url: &str, tmp: &tempfile::TempDir) -> VerificationContext {
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8 tmp");
        let mut config = Config::default();
        config.local_model.embedding_url = Some(url.to_string());
        config.local_model.embedding_model = "probe-embed".to_string();
        config.verify.semantic_weight = 0.3;
        VerificationContext {
            layout: Layout::new(root),
            current_dir: tmp.path().to_path_buf(),
            config,
            packet: Some(ImpactPacket {
                changes: vec![ChangedFile {
                    path: PathBuf::from("src/a.rs"),
                    status: "Modified".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            storage: Some(in_memory_storage()),
            no_predict: false,
            explain: false,
            health: false,
            warnings: Vec::new(),
            suppress_human_output: true,
            verbose: false,
            no_checks: None,
            coverage: None,
        }
    }

    #[test]
    #[serial(env)]
    fn no_network_optional_prediction_warns_with_reason() {
        let _env = TempEnv::set(crate::util::network::NO_NETWORK_ENV, "1");
        let probe = ConnProbe::serve_model();
        let tmp = tempfile::tempdir().expect("tmp");
        let mut ctx = ctx_with_embed(&probe.url(), &tmp);
        OutcomePredictor::predict(&mut ctx).expect("predict");
        let hits: Vec<_> = ctx
            .warnings
            .iter()
            .filter(|w| w.contains(crate::local_model::MODEL_NETWORK_DISABLED_MSG))
            .collect();
        assert_eq!(
            hits.len(),
            1,
            "expected one warning naming the D2 reason; warnings: {:?}",
            ctx.warnings
        );
        assert_eq!(probe.accepts(), 0, "offline prediction opened a connection");
    }

    #[test]
    #[serial(env)]
    fn flag_unset_optional_prediction_has_no_offline_warning() {
        let _env = TempEnv::remove(crate::util::network::NO_NETWORK_ENV);
        let probe = ConnProbe::serve_model();
        let tmp = tempfile::tempdir().expect("tmp");
        let mut ctx = ctx_with_embed(&probe.url(), &tmp);
        OutcomePredictor::predict(&mut ctx).expect("predict");
        assert!(
            ctx.warnings
                .iter()
                .all(|w| !w.contains(crate::local_model::MODEL_NETWORK_DISABLED_MSG)),
            "unexpected offline warning: {:?}",
            ctx.warnings
        );
        assert!(
            probe.accepts() >= 1,
            "flag unset: embed probe must reach the listener"
        );
    }
}
