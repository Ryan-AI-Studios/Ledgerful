use crate::commands::helpers::{get_layout, load_ledger_config};
use crate::impact::analysis::dead_code::ConfidenceScorer;
use crate::impact::packet::{ConfidenceFactor, DeadCodeFinding};
use crate::index::call_graph::{CallGraphState, call_graph_state};
use crate::index::staleness::{check_index_staleness, warn_if_stale};
use crate::index::test_links;
use crate::ledger::provenance::{ProvenanceAction, TokenProvenance};
use crate::ledger::transaction::TransactionManager;
use crate::ledger::types::{Category, TransactionRequest};
use crate::output::diagnostics::success_marker;
use camino::Utf8PathBuf;
use miette::Result;
use owo_colors::{OwoColorize, Stream, Style};
use serde::Serialize;
use std::path::Path;

/// schemaVersion 1 machine envelope for `dead-code --json` (track 0149).
///
/// `findings[].factors` reuses `DeadCodeFinding` / `ConfidenceFactor` Serialize:
/// unit variants are camelCase strings; `GitInactive` is an object
/// `{"gitInactive":{"daysSinceLastCommit":N}}` — mixed shape is intentional.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeadCodeJsonEnvelope {
    pub schema_version: u32,
    pub threshold: f64,
    pub limit: usize,
    pub include_traits: bool,
    pub include_tests: bool,
    pub include_vendor: bool,
    pub truncated: bool,
    pub finding_count: usize,
    pub findings: Vec<DeadCodeFinding>,
    pub heuristic_note: String,
    /// Whether the findings rest on a complete call graph (0715).
    pub call_graph_state: CallGraphState,
    /// Links to tests were lost since they were built (0719); left out when not.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub test_links_missing: bool,
}

const DEAD_CODE_HEURISTIC_NOTE: &str = "Heuristic evidence — not proof of dead code. Factors include reachability, git activity, and test coverage.";

/// Trait abstracting an interactive confirmation prompt so tests can inject
/// deterministic answers without relying on real TTY input.
pub trait ConfirmPrompt: Send + Sync {
    fn ask(&self, message: &str, default: bool) -> Result<bool>;
}

/// Production prompt backed by `inquire::Confirm`.
struct InquireConfirm;

impl ConfirmPrompt for InquireConfirm {
    fn ask(&self, message: &str, default: bool) -> Result<bool> {
        use inquire::Confirm;
        let answer = Confirm::new(message)
            .with_default(default)
            .prompt()
            .map_err(|e| miette::miette!("Confirmation prompt failed: {e}"))?;
        Ok(answer)
    }
}

/// A line-removal target derived from a dead-code finding. Line numbers are
/// 1-based, inclusive, matching the `project_symbols` schema used by the
/// extractors.
#[derive(Debug, Clone)]
pub struct PruneTarget {
    pub symbol_name: String,
    pub file_path: Utf8PathBuf,
    pub line_start: usize,
    pub line_end: usize,
    pub confidence: f64,
}

impl PruneTarget {
    fn provenance_line(&self) -> String {
        format!(
            "{}:{}-{} {}",
            self.file_path, self.line_start, self.line_end, self.symbol_name
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub fn execute_dead_code(
    threshold: f64,
    limit: usize,
    auto_index: bool,
    include_traits: bool,
    include_tests: bool,
    include_vendor: bool,
    prune: bool,
    expand: bool,
    explain: Option<String>,
    json: bool,
) -> Result<()> {
    execute_dead_code_with_prompt(
        threshold,
        limit,
        auto_index,
        include_traits,
        include_tests,
        include_vendor,
        prune,
        expand,
        explain,
        json,
        &InquireConfirm,
    )
}

/// Execute `dead-code` with an injectable confirmation prompt. Public so
/// integration tests can drive deterministic approval without real TTY input.
#[allow(clippy::too_many_arguments)]
pub fn execute_dead_code_with_prompt(
    threshold: f64,
    limit: usize,
    auto_index: bool,
    include_traits: bool,
    include_tests: bool,
    include_vendor: bool,
    prune: bool,
    expand: bool,
    explain: Option<String>,
    json: bool,
    prompt: &dyn ConfirmPrompt,
) -> Result<()> {
    // Early rejects (before storage/scan) — interactive combos have no JSON schema.
    if json && prune {
        return Err(miette::miette!(
            "dead-code --json cannot be combined with --prune"
        ));
    }
    if json && explain.is_some() {
        return Err(miette::miette!(
            "dead-code --json cannot be combined with --explain"
        ));
    }

    let layout = get_layout()?;
    let mut config = load_ledger_config(&layout)?;
    let threshold_days = config.index.stale_threshold_days;

    let storage = if auto_index {
        // Missing DB must still bootstrap under --auto-index (DoD-3).
        let storage = match crate::state::storage::StorageManager::open_read_only(&layout) {
            Ok(s) => s,
            Err(_) => {
                layout.ensure_state_dir()?;
                crate::state::storage::StorageManager::init_with_layout(&layout)?
            }
        };
        let (storage, _) =
            crate::index::staleness::try_auto_index(storage, threshold_days, &layout)?;
        complete_index(storage, &layout, &config)?
    } else {
        let storage = crate::state::storage::StorageManager::open_read_only(&layout)?;
        // Under --json, no [STALE] banner on stderr (machine purity).
        if explain.is_none() && !json {
            let _ = warn_if_stale(&storage, threshold_days);
        }
        storage
    };

    // Without a complete graph a called function can look dead, and without all
    // links a tested one.
    let graph_state = call_graph_state(storage.get_connection())?;
    let test_links_missing = test_links::are_missing(storage.get_connection());
    if let Some(problem) = index_problem(graph_state, test_links_missing) {
        // After --auto-index a build was already tried; its warnings name the file.
        let advice = if auto_index {
            "The rebuild did not finish or did not cover every code file; see the warnings above."
        } else {
            "Run `ledgerful index --incremental`, or pass --auto-index."
        };
        let effect = if graph_state == CallGraphState::Complete {
            "tested code can be listed as untested"
        } else {
            "live code can be listed as dead"
        };
        if prune {
            return Err(miette::miette!(
                "dead-code --prune refused: {problem}, so {effect}. {advice}"
            ));
        }
        // `--json` carries the state in its own field and keeps stderr quiet.
        if !json {
            eprintln!(
                "{} {problem}, so {effect}. {advice}",
                "WARN".if_supports_color(Stream::Stderr, |s| s.style(Style::new().yellow().bold()))
            );
        }
    }

    // CLI overrides
    config.dead_code.enabled = true;
    config.dead_code.confidence_threshold = threshold;

    let cozo = storage.cozo();
    let repo_path = layout.root.as_std_path();

    let mut scorer =
        ConfidenceScorer::new(cozo, &storage, &config.dead_code, repo_path, include_traits)
            .with_path_include(include_tests, include_vendor);

    // R1: `dead-code --explain <file>` short-circuits the full-repo scan and
    // only scores symbols for the requested file. Path normalization and
    // fallback matching is handled inside `explain_file` / `get_symbols_for_file`
    // so the command layer can pass the raw user input through.
    // (`--json --explain` is rejected above; this path is human-only.)
    if let Some(file_path) = explain {
        let target = Path::new(&file_path);

        // R2a: emit a stale-index warning before using the optimized KG path,
        // but only when the index has been built before. A missing index
        // (never built) is reported via the "not found" message below (R2
        // step 4) instead, so the stale banner is not misleading.
        if let Some(warning) = check_index_staleness(&storage, threshold_days as u64)
            && !warning.is_missing
        {
            eprintln!(
                "\n{} Index is stale — reachability results may be inaccurate. Run `{}` for up-to-date results.",
                "WARN".if_supports_color(Stream::Stderr, |s| s.style(Style::new().yellow().bold())),
                "ledgerful index --incremental"
                    .if_supports_color(Stream::Stderr, |s| s.style(Style::new().cyan().bold()))
            );
        }
        let explanation = scorer.explain_file(target)?;
        if !explanation.indexed {
            println!(
                "\nFile '{}' not found in the knowledge graph. Run `ledgerful index --incremental` if it was added recently.",
                file_path
            );
            return Ok(());
        }

        crate::output::human::print_dead_code_explanation_struct(&explanation);
        crate::output::human::print_dead_code_scope_line();
        return Ok(());
    }

    if json {
        scorer.precompute()?;
        // Honest truncation: scan_repo short-circuits at its arg, so overfetch
        // limit+1 and compare length (cannot infer from len == limit alone).
        let scan_cap = limit.saturating_add(1).max(1);
        let mut all_findings = scorer.scan_repo(scan_cap)?;
        all_findings.sort();
        let truncated = all_findings.len() > limit;
        if all_findings.len() > limit {
            all_findings.truncate(limit);
        }
        let envelope = DeadCodeJsonEnvelope {
            schema_version: 1,
            threshold,
            limit,
            include_traits,
            include_tests,
            include_vendor,
            truncated,
            finding_count: all_findings.len(),
            findings: all_findings,
            heuristic_note: DEAD_CODE_HEURISTIC_NOTE.to_string(),
            call_graph_state: graph_state,
            test_links_missing,
        };
        crate::output::json::emit(&envelope)?;
        return Ok(());
    }

    let spinner = crate::ui::spinner::Spinner::new("Precomputing dead-code evidence...");
    scorer.precompute()?;
    spinner.finish();

    let spinner = crate::ui::spinner::Spinner::new("Scanning repository for dead code...");
    let all_findings = scorer.scan_repo(limit.max(1))?;
    spinner.finish();

    // The `--limit` flag caps the number of findings *displayed*. When
    // `--prune` is active, silently truncating the candidate list would hide
    // qualifying symbols from the prune loop (M2 from Claude cross-review), so
    // we only truncate the display copy and let the prune loop see every
    // qualifying finding the scorer returned. The scorer itself already
    // short-circuits at `limit` for performance; when pruning we ask for a
    // larger ceiling so the loop is not artificially capped by the display
    // limit.
    let mut display_findings = all_findings.clone();
    display_findings.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    display_findings.truncate(limit);

    if expand || prune {
        crate::output::human::print_dead_code_summary(&display_findings, threshold, include_traits);
    } else {
        crate::output::human::print_dead_code_grouped(&display_findings);
    }
    crate::output::human::print_dead_code_scope_line();
    crate::output::human::print_dead_code_omit_footer(
        scorer.omitted_test_path_count(),
        scorer.omitted_vendor_path_count(),
    );

    // `open_read_only` returns a read-only StorageManager. Pruning writes a
    // ledger transaction, so re-open storage in read/write mode when needed.
    if prune {
        // When pruning, re-scan with a larger ceiling so the display `--limit`
        // does not artificially cap the prune candidate set. The scorer
        // short-circuits at its `limit` argument, so we only pay for a second
        // scan when the first one actually hit the cap
        // (`all_findings.len() >= limit`); otherwise the first scan already
        // returned every qualifying symbol and we reuse it (perf note from
        // Claude phase_2 review).
        let original_scan_was_capped = all_findings.len() >= limit;
        let prune_findings = if original_scan_was_capped {
            let prune_limit = limit.saturating_mul(10).max(limit).min(10_000);
            let mut scorer =
                ConfidenceScorer::new(cozo, &storage, &config.dead_code, repo_path, include_traits)
                    .with_path_include(include_tests, include_vendor);
            scorer.precompute()?;
            scorer.scan_repo(prune_limit)?
        } else {
            all_findings
        };

        let targets = build_prune_targets(&prune_findings, threshold, &layout.root)?;
        if targets.is_empty() {
            println!(
                "\n{} No high-confidence dead code to prune.",
                success_marker()
            );
        } else {
            let removed = run_prune_loop(prompt, targets)?;
            if !removed.is_empty() {
                let mut write_storage =
                    crate::state::storage::StorageManager::init_with_layout(&layout)?;
                start_prune_transaction(&mut write_storage, &removed, &layout.root)?;
                let _ = write_storage.shutdown();
            }
        }
    }

    println!(
        "\n{} Scanned repository for dead code (threshold: {:.0}%, limit: {})",
        success_marker(),
        threshold * 100.0,
        limit
    );

    Ok(())
}

/// `None` when the graph and the links to tests are complete.
fn index_problem(state: CallGraphState, test_links_missing: bool) -> Option<&'static str> {
    match (state, test_links_missing) {
        (CallGraphState::Complete, false) => None,
        (CallGraphState::Complete, true) => Some("links to tests are missing"),
        (CallGraphState::Incomplete, _) => Some("the call graph is incomplete"),
        (CallGraphState::NeverBuilt, _) => Some("the call graph was never built"),
    }
}

/// `--auto-index` repair. `try_auto_index` returns read-only storage and builds
/// neither the graph nor the links to tests, so the build needs its own writable
/// indexer.
fn complete_index(
    storage: crate::state::storage::StorageManager,
    layout: &crate::state::layout::Layout,
    config: &crate::config::model::Config,
) -> Result<crate::state::storage::StorageManager> {
    let graph_complete = call_graph_state(storage.get_connection())? == CallGraphState::Complete;
    let test_links_missing = test_links::are_missing(storage.get_connection());
    if graph_complete && !test_links_missing {
        return Ok(storage);
    }
    drop(storage);
    let writable = crate::state::storage::StorageManager::init_with_layout(layout)?;
    let mut indexer =
        crate::index::ProjectIndexer::new(writable, layout.root.clone(), config.clone());
    if !graph_complete {
        indexer.build_call_graph()?;
    }
    if test_links_missing {
        indexer.extract_test_mappings()?;
    }
    indexer.shutdown_storage()?;
    crate::state::storage::StorageManager::open_read_only(layout)
}

/// Convert findings into deterministic prune targets. Only findings whose
/// confidence strictly exceeds the threshold are eligible, and results are
/// sorted by (file_path, line_start) to make the interactive order stable and
/// avoid editing a file twice in non-deterministic order.
///
/// `repo_root` is joined with each finding's repo-relative `file_path` so the
/// returned `PruneTarget.file_path` is an absolute path that resolves
/// correctly regardless of the caller's current working directory. The
/// previous behavior passed the repo-relative path straight to
/// `std::fs::read_to_string`, which silently edited the wrong file (or
/// missed entirely) when `ledgerful dead-code --prune` was invoked from a
/// subdirectory of the repo (H1 from Claude cross-review).
fn build_prune_targets(
    findings: &[DeadCodeFinding],
    threshold: f64,
    repo_root: &camino::Utf8Path,
) -> Result<Vec<PruneTarget>> {
    let mut targets = Vec::new();
    for finding in findings {
        // The scorer already applies the configured threshold, but the CLI
        // threshold may differ from the config value; re-apply it here to honor
        // the runtime flag exactly.
        if finding.confidence <= threshold {
            continue;
        }
        // Only a symbol proven unreachable is offered. Unknown reachability
        // scores 0.0, which a low threshold still passes.
        if !finding
            .factors
            .contains(&ConfidenceFactor::UnreachableFromEntrypoints)
        {
            continue;
        }

        let Some(line_start) = finding.line_start() else {
            continue;
        };
        let Some(line_end) = finding.line_end() else {
            continue;
        };

        // Findings store repo-relative paths; join with repo_root so
        // remove_line_range reads the right file regardless of CWD.
        let relative = Utf8PathBuf::from_path_buf(finding.file_path.clone())
            .map_err(|_| miette::miette!("Dead-code file path is not valid UTF-8"))?;
        let absolute = repo_root.join(&relative);

        targets.push(PruneTarget {
            symbol_name: finding.symbol_name.clone(),
            file_path: absolute,
            line_start,
            line_end,
            confidence: finding.confidence,
        });
    }

    targets.sort_by(|a, b| {
        a.file_path
            .cmp(&b.file_path)
            .then_with(|| a.line_start.cmp(&b.line_start))
    });

    Ok(targets)
}

/// Ask the user to confirm each target, then perform the approved line
/// removals once per file against that file's original text.
///
/// All prompts run first (in the given order, with the original line numbers),
/// so a prompt error aborts before any file is written. Approved targets are
/// then grouped by physical file, so paths that name the same file (hard
/// links, symlinks, case aliases) share one batch. Each file is rewritten in a
/// single pass, which keeps every range pointing at the lines the user
/// approved.
///
/// A path whose physical identity cannot be determined is refused (it is never
/// written through), since it might alias a file being rewritten. A file whose
/// ranges are invalid, or that cannot be read or decoded as UTF-8, is left
/// byte-identical and reported; other files still proceed. A
/// write failure is also reported, but the file is rewritten in place (a
/// temp-file rename would sever hard links and replace symlinks), so a failed
/// write can leave it truncated; git is the recovery path. Only targets from
/// successfully rewritten files are returned, ordered by file then line.
fn run_prune_loop(
    prompt: &dyn ConfirmPrompt,
    targets: Vec<PruneTarget>,
) -> Result<Vec<PruneTarget>> {
    run_prune_loop_with_identity(prompt, targets, &physical_identity)
}

/// `run_prune_loop` with an injectable physical-identity lookup (test seam).
fn run_prune_loop_with_identity(
    prompt: &dyn ConfirmPrompt,
    targets: Vec<PruneTarget>,
    identity_of: &dyn Fn(&camino::Utf8Path) -> std::io::Result<FileIdentity>,
) -> Result<Vec<PruneTarget>> {
    let mut by_file: std::collections::BTreeMap<Utf8PathBuf, Vec<PruneTarget>> =
        std::collections::BTreeMap::new();
    for target in targets {
        let message = format!(
            "Remove '{}' in {} (lines {}-{}, confidence {:.0}%)?",
            target.symbol_name,
            target.file_path,
            target.line_start,
            target.line_end,
            target.confidence * 100.0
        );

        let approved = prompt.ask(&message, false)?;
        if !approved {
            println!("  Skipped {}", target.symbol_name);
            continue;
        }
        by_file
            .entry(target.file_path.clone())
            .or_default()
            .push(target);
    }

    let (batches, refused) = group_by_physical_file(by_file, identity_of);
    for RefusedPath {
        path,
        targets,
        error,
    } in &refused
    {
        for target in targets {
            eprintln!(
                "  Could not remove {} from {path}: cannot determine the file's identity ({error}); not pruned through this path",
                target.symbol_name
            );
        }
    }

    let mut removed = Vec::new();
    for batch in batches {
        let PruneBatch {
            path: file_path,
            identity,
            aliases,
            targets: mut file_targets,
        } = batch;
        if !aliases.is_empty() {
            let names: Vec<&str> = aliases.iter().map(|p| p.as_str()).collect();
            println!(
                "  Note: {} refer(s) to the same file as {file_path}; applying their ranges together",
                names.join(", ")
            );
        }
        file_targets.sort_by(|a, b| {
            a.line_start
                .cmp(&b.line_start)
                .then_with(|| a.line_end.cmp(&b.line_end))
                .then_with(|| a.symbol_name.cmp(&b.symbol_name))
                .then_with(|| a.file_path.cmp(&b.file_path))
        });
        let ranges: Vec<(usize, usize)> = file_targets
            .iter()
            .map(|t| (t.line_start, t.line_end))
            .collect();

        match apply_line_ranges(&file_path, &ranges, Some(identity)) {
            Ok(()) => {
                let merged = count_overlapping_ranges(&ranges);
                if merged > 0 {
                    println!("  Merged {merged} overlapping range(s) in {file_path}");
                }
                for target in file_targets {
                    println!(
                        "  Removed {} ({}:{}-{})",
                        target.symbol_name, target.file_path, target.line_start, target.line_end
                    );
                    removed.push(target);
                }
            }
            Err(e) => {
                for target in &file_targets {
                    eprintln!(
                        "  Could not remove {} from {}: {e}",
                        target.symbol_name, target.file_path
                    );
                }
            }
        }
    }
    Ok(removed)
}

/// Approved targets for one physical file. `path` is the first indexed path
/// (in path order) and is the one read and written; `aliases` are other
/// indexed paths that resolve to the same file. `identity` is the file's
/// identity at grouping time; the apply step re-checks it on the handle it
/// writes through.
struct PruneBatch {
    path: Utf8PathBuf,
    identity: FileIdentity,
    aliases: Vec<Utf8PathBuf>,
    targets: Vec<PruneTarget>,
}

/// An indexed path whose physical identity could not be determined. Its
/// targets are refused (the file is not written through this path).
struct RefusedPath {
    path: Utf8PathBuf,
    targets: Vec<PruneTarget>,
    error: std::io::Error,
}

/// Physical identity of a file: the volume (Windows volume serial, Unix
/// device) plus the file id (Windows 128-bit `FileIdInfo` id, Unix inode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FileIdentity {
    volume: u64,
    file_id: [u8; 16],
}

/// Resolve the physical identity of the file `path` names, following
/// symlinks: open it, query the identity of the open handle, close it.
fn physical_identity(path: &camino::Utf8Path) -> std::io::Result<FileIdentity> {
    let file = std::fs::File::open(path.as_std_path())?;
    file_identity(&file)
}

/// Physical identity of an open file. On Unix this is the handle's `dev` and
/// `ino`; on Windows it is the volume serial plus the full 128-bit
/// `FileIdInfo` id (the legacy 64-bit index can collide on ReFS).
#[cfg(unix)]
fn file_identity(file: &std::fs::File) -> std::io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    let mut file_id = [0u8; 16];
    file_id[..8].copy_from_slice(&meta.ino().to_le_bytes());
    Ok(FileIdentity {
        volume: meta.dev(),
        file_id,
    })
}

#[cfg(windows)]
fn file_identity(file: &std::fs::File) -> std::io::Result<FileIdentity> {
    use std::mem::{MaybeUninit, size_of};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut id = MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: `file` owns a live HANDLE for the duration of this call and
    // `id` is a writable buffer of exactly the size passed.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            id.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0;
    if !ok {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the FileIdInfo query succeeded and initialized the structure.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let id = unsafe { id.assume_init() };
    Ok(FileIdentity {
        volume: id.VolumeSerialNumber,
        file_id: id.FileId.Identifier,
    })
}

#[cfg(not(any(unix, windows)))]
fn file_identity(_file: &std::fs::File) -> std::io::Result<FileIdentity> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "physical file identity is not supported on this platform",
    ))
}

/// Merge per-path batches whose paths name the same physical file (same
/// volume and file id, which covers hard links, symlinks and case-insensitive
/// aliases). Without this, two batches for one file would be applied one after
/// the other, and the second would delete lines from already-shifted text.
/// Merging is correct because aliases share the same bytes, so every range
/// refers to the same original lines.
///
/// Fail-closed: a path whose identity cannot be determined is refused rather
/// than given its own batch, because it might be an alias of a file that is
/// about to be rewritten. Every identity is resolved before any write, and no
/// file stays open after its own lookup.
fn group_by_physical_file(
    by_file: std::collections::BTreeMap<Utf8PathBuf, Vec<PruneTarget>>,
    identity_of: &dyn Fn(&camino::Utf8Path) -> std::io::Result<FileIdentity>,
) -> (Vec<PruneBatch>, Vec<RefusedPath>) {
    let mut batches: Vec<PruneBatch> = Vec::new();
    let mut refused = Vec::new();
    let mut index_by_identity: std::collections::HashMap<FileIdentity, usize> =
        std::collections::HashMap::new();
    for (path, targets) in by_file {
        let identity = match identity_of(&path) {
            Ok(identity) => identity,
            Err(error) => {
                refused.push(RefusedPath {
                    path,
                    targets,
                    error,
                });
                continue;
            }
        };
        match index_by_identity
            .get(&identity)
            .copied()
            .and_then(|i| batches.get_mut(i))
        {
            Some(batch) => {
                batch.aliases.push(path);
                batch.targets.extend(targets);
            }
            None => {
                index_by_identity.insert(identity, batches.len());
                batches.push(PruneBatch {
                    path,
                    identity,
                    aliases: Vec::new(),
                    targets,
                });
            }
        }
    }
    (batches, refused)
}

/// Count ranges that overlap (share at least one line with) an earlier range
/// when sorted by start. Adjacent ranges are not counted.
fn count_overlapping_ranges(ranges: &[(usize, usize)]) -> usize {
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable();
    let mut count = 0;
    let mut max_end: Option<usize> = None;
    for (start, end) in sorted {
        if let Some(prev_end) = max_end
            && start <= prev_end
        {
            count += 1;
        }
        max_end = Some(max_end.map_or(end, |m| m.max(end)));
    }
    count
}

/// Start a PENDING ledger transaction documenting the removed symbols.
/// Uses the repo root as the entity and records per-symbol token provenance.
fn start_prune_transaction(
    storage: &mut crate::state::storage::StorageManager,
    removed: &[PruneTarget],
    root: &Utf8PathBuf,
) -> Result<()> {
    use crate::ledger::db::LedgerDb;

    let mut tx_mgr = TransactionManager::new(storage, root.as_std_path().to_path_buf(), {
        // A fresh config load is required because the earlier config is tied
        // to the repo layout, not the storage manager lifetime.
        let layout = get_layout()?;
        load_ledger_config(&layout)?
    });

    let provenance_lines: Vec<String> = removed.iter().map(|t| t.provenance_line()).collect();
    let message = format!(
        "Pruned {} dead-code symbol(s): {}",
        removed.len(),
        provenance_lines.join("; ")
    );

    let entity = ".".to_string();
    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Refactor,
            entity: entity.clone(),
            planned_action: Some(message.clone()),
            source: Some("dead-code --prune".to_string()),
            ..Default::default()
        })
        .map_err(|e| miette::miette!("Failed to start ledger transaction: {e}"))?;

    let db = LedgerDb::new(tx_mgr.get_connection());
    for target in removed {
        let normalized = crate::util::path::normalize_relative_path(
            root.as_std_path(),
            target.file_path.as_str(),
        )
        .map_err(|e| miette::miette!("Path normalization failed: {e}"))?;
        let prov = TokenProvenance {
            id: None,
            tx_id: tx_id.clone(),
            entity: target.file_path.as_str().to_string(),
            entity_normalized: normalized,
            symbol_name: target.symbol_name.clone(),
            symbol_type: "Unknown".to_string(),
            action: ProvenanceAction::Deleted,
        };
        db.insert_token_provenance(&prov)
            .map_err(|e| miette::miette!("Failed to record token provenance: {e}"))?;
    }

    println!(
        "\n{} Started pending ledger transaction {} documenting removed symbols.",
        success_marker(),
        tx_id
    );
    println!(
        "    Run `ledgerful ledger commit {} --summary <what> --reason <why>` after tests pass.",
        tx_id
    );

    Ok(())
}

/// Remove a 1-based inclusive line range from a UTF-8 file.
///
/// Strategy when removing the last content in a file: leave a single trailing
/// newline rather than deleting the file or leaving a module comment. This is
/// the safe default — an empty source file can confuse module discovery in
/// Rust/Cargo projects, while a file with only a comment is still a valid
/// module. A single newline is also deterministic and diff-friendly.
pub fn remove_line_range(path: &Utf8PathBuf, line_start: usize, line_end: usize) -> Result<()> {
    remove_line_ranges(path, &[(line_start, line_end)])
}

/// Remove several 1-based inclusive line ranges from a UTF-8 file in one pass.
///
/// Every range is interpreted against the file's original text, so the order
/// of `ranges` does not matter. Overlapping or nested ranges are unioned (a
/// line is removed if any range covers it). Each kept line keeps its own
/// terminator byte-for-byte (`\n` or `\r\n`). If the original had no final
/// newline and its last line is removed, the terminator now ending the new
/// last line is dropped. When that new last line is blank, the result ends
/// with the preceding line's terminator (`"keep\n\ndead"` minus line 3 gives
/// `"keep\n"`), matching the previous behaviour. If every line is removed,
/// one terminator is left (`"\r\n"` when the file's first line ended in CRLF,
/// otherwise `"\n"`); see `remove_line_range` for why.
///
/// The whole call is refused, leaving the file byte-identical, if any range
/// is invalid or starts past the end of the file, or if the file cannot be
/// read or is not valid UTF-8. A range whose end runs past the last line is
/// clamped.
///
/// The file is opened once for read and write (without truncation), read
/// through that handle, and rewritten in place through the same handle:
/// first `set_len` to the new (never larger) length, then seek to start and
/// write. In-place writing preserves hard links and symlinks, which a
/// temp-file rename would sever or replace. If `set_len` is refused (for
/// example, Windows with a user-mapped section open), nothing has been
/// written and the file is byte-identical. A failure after `set_len`
/// succeeded can leave the file truncated or partially written; git is the
/// recovery path.
pub fn remove_line_ranges(path: &Utf8PathBuf, ranges: &[(usize, usize)]) -> Result<()> {
    apply_line_ranges(path, ranges, None)
}

/// `remove_line_ranges`, optionally refusing (file untouched) when the file
/// the opened handle refers to is not `expected` (for example, the path was
/// replaced after the prune batches were grouped by identity).
fn apply_line_ranges(
    path: &Utf8PathBuf,
    ranges: &[(usize, usize)],
    expected: Option<FileIdentity>,
) -> Result<()> {
    apply_line_ranges_with(path, ranges, expected, &|file, len| file.set_len(len))
}

/// `apply_line_ranges` with an injectable `set_len` (test seam).
fn apply_line_ranges_with(
    path: &Utf8PathBuf,
    ranges: &[(usize, usize)],
    expected: Option<FileIdentity>,
    set_len: &dyn Fn(&std::fs::File, u64) -> std::io::Result<()>,
) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};

    for &(line_start, line_end) in ranges {
        if line_start == 0 || line_end == 0 || line_start > line_end {
            return Err(miette::miette!(
                "Invalid line range: {}-{}",
                line_start,
                line_end
            ));
        }
    }
    if ranges.is_empty() {
        return Ok(());
    }

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.as_std_path())
        .map_err(|e| miette::miette!("Failed to open {} for reading and writing: {e}", path))?;
    if let Some(expected) = expected {
        let actual = file_identity(&file)
            .map_err(|e| miette::miette!("Cannot determine the identity of {}: {e}", path))?;
        if actual != expected {
            return Err(miette::miette!(
                "{} changed since it was identified (it now refers to a different file); not pruned",
                path
            ));
        }
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| miette::miette!("Failed to read {}: {e}", path))?;
    let content = std::str::from_utf8(&bytes)
        .map_err(|e| miette::miette!("Failed to read {}: file is not valid UTF-8 ({e})", path))?;

    // `split_inclusive` keeps each line's own terminator attached.
    let lines: Vec<&str> = content.split_inclusive('\n').collect();

    let mut delete = vec![false; lines.len()];
    for &(line_start, line_end) in ranges {
        if line_start > lines.len() {
            return Err(miette::miette!(
                "Line range {}-{} is outside file {} ({} lines)",
                line_start,
                line_end,
                path,
                lines.len()
            ));
        }
        let start = line_start - 1;
        let end = line_end.min(lines.len());
        for flag in &mut delete[start..end] {
            *flag = true;
        }
    }

    let mut new_content = String::with_capacity(content.len());
    for (line, deleted) in lines.iter().zip(&delete) {
        if !deleted {
            new_content.push_str(line);
        }
    }

    if new_content.is_empty() {
        // Safe default: leave exactly one line terminator, matching the
        // file's style.
        let crlf = lines.first().is_some_and(|l| l.ends_with("\r\n"));
        new_content.push_str(if crlf { "\r\n" } else { "\n" });
    } else if !content.ends_with('\n') {
        // The original had no final newline; if its last line was removed,
        // drop the terminator now ending the new last line. A blank new last
        // line is exactly a terminator, so this removes that blank line.
        if new_content.ends_with("\r\n") {
            new_content.truncate(new_content.len() - 2);
        } else if new_content.ends_with('\n') {
            new_content.truncate(new_content.len() - 1);
        }
    }

    let new_bytes = new_content.as_bytes();
    // Pruning only removes lines, so the result never grows. Shrinking first
    // means a refused `set_len` (e.g. Windows with a user-mapped section open)
    // happens before any byte is written.
    if new_bytes.len() > bytes.len() {
        return Err(miette::miette!(
            "Refusing to rewrite {}: pruned content ({} bytes) is longer than the original ({} bytes)",
            path,
            new_bytes.len(),
            bytes.len()
        ));
    }
    set_len(&file, new_bytes.len() as u64)
        .map_err(|e| miette::miette!("Failed to shrink {} (file left unchanged): {e}", path))?;
    file.seek(SeekFrom::Start(0))
        .and_then(|_| file.write_all(new_bytes))
        .and_then(|()| file.flush())
        .map_err(|e| miette::miette!("Failed to write {}: {e}", path))?;

    Ok(())
}

#[cfg(test)]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
mod tests {
    use super::*;
    struct _AlwaysYes;
    impl ConfirmPrompt for _AlwaysYes {
        fn ask(&self, _message: &str, _default: bool) -> Result<bool> {
            Ok(true)
        }
    }

    struct _AlwaysNo;
    impl ConfirmPrompt for _AlwaysNo {
        fn ask(&self, _message: &str, _default: bool) -> Result<bool> {
            Ok(false)
        }
    }

    #[test]
    fn prune_offers_only_symbols_proven_unreachable() {
        let finding = |name: &str, factors: Vec<ConfidenceFactor>| DeadCodeFinding {
            symbol_name: name.into(),
            file_path: std::path::PathBuf::from("src/u.rs"),
            confidence: 0.66,
            factors,
            recommendation: "review".into(),
            line_start: Some(1),
            line_end: Some(2),
        };
        // Unknown reachability carries no reachability factor, whatever else it has.
        let findings = [
            finding("unknown", vec![ConfidenceFactor::NoTestCoverage]),
            finding(
                "unreachable",
                vec![ConfidenceFactor::UnreachableFromEntrypoints],
            ),
        ];
        let targets = build_prune_targets(&findings, 0.0, camino::Utf8Path::new("repo")).unwrap();
        let names: Vec<&str> = targets.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, ["unreachable"]);
    }

    #[test]
    fn remove_line_range_basic() {
        let tmp = tempfile::tempdir().unwrap();
        let file = Utf8PathBuf::from_path_buf(tmp.path().join("sample.rs")).unwrap();
        std::fs::write(&file, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();

        remove_line_range(&file, 2, 2).unwrap();
        let content = std::fs::read_to_string(&file).unwrap();
        assert_eq!(content, "fn a() {}\nfn c() {}\n");
    }

    #[test]
    fn remove_line_range_preserves_no_trailing_newline() {
        let tmp = tempfile::tempdir().unwrap();
        let file = Utf8PathBuf::from_path_buf(tmp.path().join("sample.rs")).unwrap();
        std::fs::write(&file, "fn a() {}\nfn b() {}\nfn c() {}").unwrap();

        remove_line_range(&file, 2, 2).unwrap();
        let content = std::fs::read_to_string(&file).unwrap();
        assert_eq!(content, "fn a() {}\nfn c() {}");
    }

    #[test]
    fn remove_line_range_last_content_leaves_newline() {
        let tmp = tempfile::tempdir().unwrap();
        let file = Utf8PathBuf::from_path_buf(tmp.path().join("sample.rs")).unwrap();
        std::fs::write(&file, "fn dead() {}\n").unwrap();

        remove_line_range(&file, 1, 1).unwrap();
        let content = std::fs::read_to_string(&file).unwrap();
        assert_eq!(content, "\n");
    }

    #[test]
    fn remove_line_range_invalid_range_is_error() {
        let tmp = tempfile::tempdir().unwrap();
        let file = Utf8PathBuf::from_path_buf(tmp.path().join("sample.rs")).unwrap();
        std::fs::write(&file, "fn a() {}\n").unwrap();

        assert!(remove_line_range(&file, 2, 1).is_err());
        assert!(remove_line_range(&file, 5, 5).is_err());
    }

    fn target(file: &Utf8PathBuf, name: &str, start: usize, end: usize) -> PruneTarget {
        PruneTarget {
            symbol_name: name.to_string(),
            file_path: file.clone(),
            line_start: start,
            line_end: end,
            confidence: 0.9,
        }
    }

    fn temp_file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> Utf8PathBuf {
        let file = Utf8PathBuf::from_path_buf(dir.path().join(name)).unwrap();
        std::fs::write(&file, bytes).unwrap();
        file
    }

    #[test]
    fn prune_three_symbols_one_file_removes_exact_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let file = temp_file(
            &tmp,
            "lib.rs",
            b"dead_a\nk1\ndead_b\nk2\ndead_c\nk3\nk4\nk5\n",
        );
        let targets = vec![
            target(&file, "dead_a", 1, 1),
            target(&file, "dead_b", 3, 3),
            target(&file, "dead_c", 5, 5),
        ];

        let removed = run_prune_loop(&_AlwaysYes, targets).unwrap();

        let content = std::fs::read(&file).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&content),
            "k1\nk2\nk3\nk4\nk5\n",
            "prune must delete exactly the approved lines"
        );
        let names: Vec<&str> = removed.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, vec!["dead_a", "dead_b", "dead_c"]);
    }

    #[test]
    fn prune_single_symbol_crlf_file__preserves_crlf() {
        let tmp = tempfile::tempdir().unwrap();
        let file = temp_file(
            &tmp,
            "lib.rs",
            b"fn a() {}\r\nfn dead() {}\r\nfn c() {}\r\n",
        );

        let removed = run_prune_loop(&_AlwaysYes, vec![target(&file, "dead", 2, 2)]).unwrap();

        let content = std::fs::read(&file).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&content),
            "fn a() {}\r\nfn c() {}\r\n",
            "CRLF terminators must be preserved"
        );
        assert_eq!(removed.len(), 1);
    }

    /// Run `run_prune_loop` over a fresh file and return (bytes, removed names).
    fn prune_bytes(input: &[u8], ranges: &[(usize, usize)]) -> (Vec<u8>, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        let file = temp_file(&tmp, "lib.rs", input);
        let targets = ranges
            .iter()
            .enumerate()
            .map(|(i, &(s, e))| target(&file, &format!("sym{s}_{e}_{i}"), s, e))
            .collect();
        let removed = run_prune_loop(&_AlwaysYes, targets).unwrap();
        let names = removed.into_iter().map(|t| t.symbol_name).collect();
        (std::fs::read(&file).unwrap(), names)
    }

    const TEN: &[u8] = b"l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";

    #[rstest::rstest]
    #[case::adjacent(&[(1, 2), (3, 4)], b"l5\nl6\nl7\nl8\nl9\nl10\n")]
    #[case::nested(&[(2, 6), (3, 4)], b"l1\nl7\nl8\nl9\nl10\n")]
    #[case::partial_overlap(&[(1, 3), (3, 5)], b"l6\nl7\nl8\nl9\nl10\n")]
    #[case::shuffled_order(&[(9, 9), (1, 1), (5, 6)], b"l2\nl3\nl4\nl7\nl8\nl10\n")]
    #[case::nested_reversed(&[(3, 4), (2, 6)], b"l1\nl7\nl8\nl9\nl10\n")]
    fn prune_multiple_ranges_one_file__removes_union(
        #[case] ranges: &[(usize, usize)],
        #[case] expected: &[u8],
    ) {
        let (bytes, names) = prune_bytes(TEN, ranges);
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            String::from_utf8_lossy(expected)
        );
        assert_eq!(names.len(), ranges.len());
    }

    #[rstest::rstest]
    #[case::crlf_two_ranges(b"a\r\nb\r\nc\r\nd\r\ne\r\n", &[(2, 2), (4, 4)], b"a\r\nc\r\ne\r\n")]
    #[case::mixed_endings(b"a\r\nb\nc\r\nd\ne", &[(2, 2), (3, 3)], b"a\r\nd\ne")]
    #[case::mixed_keep_each_terminator(b"a\nb\r\nc\nd\r\n", &[(1, 1)], b"b\r\nc\nd\r\n")]
    #[case::crlf_all_removed(b"a\r\nb\r\n", &[(1, 2)], b"\r\n")]
    #[case::crlf_no_final_newline_last_removed(b"a\r\nb\r\nc", &[(3, 3)], b"a\r\nb")]
    fn prune_crlf_and_mixed__preserves_each_terminator(
        #[case] input: &[u8],
        #[case] ranges: &[(usize, usize)],
        #[case] expected: &[u8],
    ) {
        let (bytes, _) = prune_bytes(input, ranges);
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            String::from_utf8_lossy(expected)
        );
    }

    #[rstest::rstest]
    #[case::single_lf(b"fn a() {}\nfn b() {}\nfn c() {}\n", &[(2, 2)], b"fn a() {}\nfn c() {}\n")]
    #[case::no_final_newline_middle(b"fn a() {}\nfn b() {}\nfn c() {}", &[(2, 2)], b"fn a() {}\nfn c() {}")]
    #[case::no_final_newline_last(b"fn a() {}\nfn b() {}\nfn c() {}", &[(3, 3)], b"fn a() {}\nfn b() {}")]
    #[case::all_removed_lf(b"fn dead() {}\n", &[(1, 1)], b"\n")]
    #[case::all_removed_no_newline(b"fn dead() {}", &[(1, 1)], b"\n")]
    #[case::end_past_eof_clamped(b"a\nb\nc\n", &[(2, 9)], b"a\n")]
    #[case::no_final_newline_after_blank_line(b"keep\n\ndead", &[(3, 3)], b"keep\n")]
    fn prune_lf_controls__match_previous_behaviour(
        #[case] input: &[u8],
        #[case] ranges: &[(usize, usize)],
        #[case] expected: &[u8],
    ) {
        let (bytes, _) = prune_bytes(input, ranges);
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            String::from_utf8_lossy(expected)
        );
    }

    #[test]
    fn prune_same_input_twice_and_reversed__byte_identical() {
        let tmp = tempfile::tempdir().unwrap();
        let input: &[u8] = b"x1\r\nk1\nx2\r\nx3\nk2\r\nk3";
        let a = temp_file(&tmp, "a.rs", input);
        let b = temp_file(&tmp, "b.rs", input);
        let c = temp_file(&tmp, "c.rs", input);
        let make = |file: &Utf8PathBuf| {
            vec![
                target(file, "x1", 1, 1),
                target(file, "x2", 3, 3),
                target(file, "x23", 3, 4),
            ]
        };

        let removed_a = run_prune_loop(&_AlwaysYes, make(&a)).unwrap();
        let removed_b = run_prune_loop(&_AlwaysYes, make(&b)).unwrap();
        let mut reversed = make(&c);
        reversed.reverse();
        let removed_c = run_prune_loop(&_AlwaysYes, reversed).unwrap();

        let bytes_a = std::fs::read(&a).unwrap();
        assert_eq!(bytes_a, b"k1\nk2\r\nk3");
        assert_eq!(bytes_a, std::fs::read(&b).unwrap());
        assert_eq!(bytes_a, std::fs::read(&c).unwrap());

        let summarize = |r: &[PruneTarget]| {
            r.iter()
                .map(|t| (t.symbol_name.clone(), t.line_start, t.line_end))
                .collect::<Vec<_>>()
        };
        let expected = vec![
            ("x1".to_string(), 1, 1),
            ("x2".to_string(), 3, 3),
            ("x23".to_string(), 3, 4),
        ];
        assert_eq!(summarize(&removed_a), expected);
        assert_eq!(summarize(&removed_b), expected);
        assert_eq!(summarize(&removed_c), expected);
    }

    #[test]
    fn prune_non_utf8_file__untouched_and_other_file_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_bytes: &[u8] = b"a\n\xff\xfe\nb\n";
        let bad = temp_file(&tmp, "bad.rs", bad_bytes);
        let good = temp_file(&tmp, "good.rs", b"d1\nk1\nd2\nk2\n");
        let targets = vec![
            target(&bad, "bad_sym", 1, 1),
            target(&good, "d1", 1, 1),
            target(&good, "d2", 3, 3),
        ];

        let removed = run_prune_loop(&_AlwaysYes, targets).unwrap();

        assert_eq!(std::fs::read(&bad).unwrap(), bad_bytes);
        assert_eq!(std::fs::read(&good).unwrap(), b"k1\nk2\n");
        let names: Vec<&str> = removed.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, vec!["d1", "d2"]);
    }

    #[test]
    fn prune_out_of_range_target__refuses_whole_file_and_other_file_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let refused_bytes: &[u8] = b"d1\nk1\nk2\n";
        let refused = temp_file(&tmp, "a_refused.rs", refused_bytes);
        let good = temp_file(&tmp, "b_good.rs", b"k1\nd1\nd2\nk2\n");
        let targets = vec![
            target(&refused, "valid_in_refused", 1, 1),
            target(&refused, "past_eof", 10, 12),
            target(&good, "g1", 2, 2),
            target(&good, "g2", 3, 3),
        ];

        let removed = run_prune_loop(&_AlwaysYes, targets).unwrap();

        assert_eq!(std::fs::read(&refused).unwrap(), refused_bytes);
        assert_eq!(std::fs::read(&good).unwrap(), b"k1\nk2\n");
        let names: Vec<&str> = removed.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, vec!["g1", "g2"]);
    }

    #[test]
    fn prune_declined_targets__not_removed() {
        struct YesForA;
        impl ConfirmPrompt for YesForA {
            fn ask(&self, message: &str, _default: bool) -> Result<bool> {
                Ok(message.contains("'dead_a'"))
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let file = temp_file(&tmp, "lib.rs", b"dead_a\nk1\ndead_b\nk2\n");
        let targets = vec![target(&file, "dead_a", 1, 1), target(&file, "dead_b", 3, 3)];

        let removed = run_prune_loop(&YesForA, targets).unwrap();

        assert_eq!(std::fs::read(&file).unwrap(), b"k1\ndead_b\nk2\n");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].symbol_name, "dead_a");
    }

    #[test]
    fn prune_prompt_error__aborts_before_any_write() {
        struct FailSecond(std::sync::atomic::AtomicUsize);
        impl ConfirmPrompt for FailSecond {
            fn ask(&self, _message: &str, _default: bool) -> Result<bool> {
                let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    Ok(true)
                } else {
                    Err(miette::miette!("prompt interrupted"))
                }
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let input_a: &[u8] = b"dead_a\nk1\n";
        let input_b: &[u8] = b"k2\ndead_b\n";
        let file_a = temp_file(&tmp, "a.rs", input_a);
        let file_b = temp_file(&tmp, "b.rs", input_b);
        // The first prompt (file a) is approved; the second (file b) fails.
        let targets = vec![
            target(&file_a, "dead_a", 1, 1),
            target(&file_b, "dead_b", 2, 2),
        ];

        let result = run_prune_loop(&FailSecond(std::sync::atomic::AtomicUsize::new(0)), targets);

        assert!(
            result
                .as_ref()
                .is_err_and(|e| e.to_string().contains("prompt interrupted")),
            "expected prompt error, got {result:?}"
        );
        assert_eq!(std::fs::read(&file_a).unwrap(), input_a);
        assert_eq!(std::fs::read(&file_b).unwrap(), input_b);
    }

    #[test]
    fn prune_hard_linked_paths__applied_once_against_original() {
        let tmp = tempfile::tempdir().unwrap();
        let a = temp_file(&tmp, "a.rs", b"dead1\nkeep\ndead2\nlast\n");
        let b = Utf8PathBuf::from_path_buf(tmp.path().join("b.rs")).unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        let targets = vec![target(&a, "dead1", 1, 1), target(&b, "dead2", 3, 3)];

        let removed = run_prune_loop(&_AlwaysYes, targets).unwrap();

        // Both paths name one physical file: both ranges must be applied to
        // its original text in one pass, so the live line `last` survives.
        assert_eq!(
            String::from_utf8_lossy(&std::fs::read(&a).unwrap()),
            "keep\nlast\n"
        );
        assert_eq!(std::fs::read(&b).unwrap(), b"keep\nlast\n");
        let names: Vec<&str> = removed.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, vec!["dead1", "dead2"]);
    }

    #[test]
    fn prune_hard_linked_paths_one_refused__whole_file_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let input: &[u8] = b"dead1\nkeep\nlast\n";
        let a = temp_file(&tmp, "a.rs", input);
        let b = Utf8PathBuf::from_path_buf(tmp.path().join("b.rs")).unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        let targets = vec![target(&a, "dead1", 1, 1), target(&b, "past_eof", 9, 9)];

        let removed = run_prune_loop(&_AlwaysYes, targets).unwrap();

        assert_eq!(
            String::from_utf8_lossy(&std::fs::read(&a).unwrap()),
            String::from_utf8_lossy(input)
        );
        assert!(removed.is_empty(), "got {removed:?}");
    }

    #[test]
    fn prune_hard_link_identity_lookup_fails__alias_refused_first_pruned_once() {
        let tmp = tempfile::tempdir().unwrap();
        let a = temp_file(&tmp, "a.rs", b"dead1\nkeep\ndead2\nlast\n");
        let b = Utf8PathBuf::from_path_buf(tmp.path().join("b.rs")).unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        let targets = vec![target(&a, "dead1", 1, 1), target(&b, "dead2", 3, 3)];
        let failing_path = b.clone();
        let identity_of = |p: &camino::Utf8Path| {
            if p == failing_path {
                Err(std::io::Error::other("injected identity failure"))
            } else {
                physical_identity(p)
            }
        };

        let removed = run_prune_loop_with_identity(&_AlwaysYes, targets, &identity_of).unwrap();

        // b.rs is refused (never written through); a.rs is pruned once,
        // against its original text, so only line 1 is removed.
        assert_eq!(
            String::from_utf8_lossy(&std::fs::read(&a).unwrap()),
            "keep\ndead2\nlast\n"
        );
        let names: Vec<&str> = removed.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, vec!["dead1"]);
    }

    #[test]
    fn prune_path_replaced_by_hard_link_after_grouping__refused_no_live_line_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let content: &[u8] = b"dead1\nkeep\ndead2\nlast\n";
        let a = temp_file(&tmp, "a.rs", content);
        let b = temp_file(&tmp, "b.rs", content);
        let targets = vec![target(&a, "dead1", 1, 1), target(&b, "dead2", 3, 3)];
        let swap_path = b.clone();
        let link_source = a.clone();
        // Grouping sees b.rs as its own file; right after its identity is
        // taken, b.rs is replaced by a hard link to a.rs (a TOCTOU race).
        let identity_of = |p: &camino::Utf8Path| {
            let identity = physical_identity(p);
            if p == swap_path {
                assert!(
                    identity.is_ok(),
                    "initial identity lookup of b.rs must succeed before the swap: {identity:?}"
                );
                std::fs::remove_file(&swap_path).unwrap();
                std::fs::hard_link(&link_source, &swap_path).unwrap();
            }
            identity
        };

        let removed = run_prune_loop_with_identity(&_AlwaysYes, targets, &identity_of).unwrap();

        // a.rs is pruned once; the b.rs batch must be refused rather than
        // applying line 3 to the already-shifted text (which would delete `last`).
        assert_eq!(
            String::from_utf8_lossy(&std::fs::read(&a).unwrap()),
            "keep\ndead2\nlast\n"
        );
        let names: Vec<&str> = removed.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, vec!["dead1"]);
    }

    #[test]
    fn apply_set_len_refused__file_byte_identical() {
        // Models Windows refusing to shrink a file that has a user-mapped
        // section open: set_len fails, and nothing may have been written.
        let tmp = tempfile::tempdir().unwrap();
        let input: &[u8] = b"dead1\nkeep\ndead2\nlast\n";
        let file = temp_file(&tmp, "a.rs", input);
        let expected = physical_identity(&file).unwrap();

        let err = apply_line_ranges_with(&file, &[(1, 1), (3, 3)], Some(expected), &|_, _| {
            Err(std::io::Error::other("injected set_len failure"))
        })
        .unwrap_err()
        .to_string();

        assert!(err.contains("injected set_len failure"), "got {err}");
        assert!(err.contains("a.rs"), "got {err}");
        assert_eq!(
            String::from_utf8_lossy(&std::fs::read(&file).unwrap()),
            String::from_utf8_lossy(input)
        );
    }

    #[test]
    fn prune_identity_lookup_fails__file_byte_identical() {
        let tmp = tempfile::tempdir().unwrap();
        let input: &[u8] = b"dead\nkeep\n";
        let a = temp_file(&tmp, "a.rs", input);
        let identity_of = |_: &camino::Utf8Path| -> std::io::Result<FileIdentity> {
            Err(std::io::Error::other("injected"))
        };

        let removed =
            run_prune_loop_with_identity(&_AlwaysYes, vec![target(&a, "dead", 1, 1)], &identity_of)
                .unwrap();

        assert_eq!(std::fs::read(&a).unwrap(), input);
        assert!(removed.is_empty(), "got {removed:?}");
    }

    #[test]
    fn physical_identity__hard_links_equal_distinct_files_differ() {
        let tmp = tempfile::tempdir().unwrap();
        let a = temp_file(&tmp, "a.rs", b"x\n");
        let c = temp_file(&tmp, "c.rs", b"x\n");
        let b = Utf8PathBuf::from_path_buf(tmp.path().join("b.rs")).unwrap();
        std::fs::hard_link(&a, &b).unwrap();

        let id_a = physical_identity(&a).unwrap();
        assert_eq!(id_a, physical_identity(&b).unwrap());
        assert_ne!(id_a, physical_identity(&c).unwrap());
        let missing = Utf8PathBuf::from_path_buf(tmp.path().join("missing.rs")).unwrap();
        assert!(physical_identity(&missing).is_err());
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn prune_symlinked_paths__applied_once_against_original() {
        let tmp = tempfile::tempdir().unwrap();
        let real = temp_file(&tmp, "real.rs", b"dead1\nkeep\ndead2\nlast\n");
        let link = Utf8PathBuf::from_path_buf(tmp.path().join("link.rs")).unwrap();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&real, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&real, &link);
        if let Err(e) = made {
            // Windows without Developer Mode or admin cannot create symlinks
            // (ERROR_PRIVILEGE_NOT_HELD). Any other failure is a test failure.
            #[cfg(windows)]
            if e.raw_os_error() == Some(1314) {
                eprintln!("skipping symlink alias test: privilege not held ({e})");
                return;
            }
            panic!("could not create symlink: {e}");
        }
        let targets = vec![target(&real, "dead1", 1, 1), target(&link, "dead2", 3, 3)];

        let removed = run_prune_loop(&_AlwaysYes, targets).unwrap();

        assert_eq!(
            String::from_utf8_lossy(&std::fs::read(&real).unwrap()),
            "keep\nlast\n"
        );
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the symlink itself must not be replaced"
        );
        let names: Vec<&str> = removed.iter().map(|t| t.symbol_name.as_str()).collect();
        assert_eq!(names, vec!["dead1", "dead2"]);
    }

    #[test]
    fn remove_line_ranges_unsorted_overlapping__removes_union() {
        let tmp = tempfile::tempdir().unwrap();
        let file = temp_file(&tmp, "lib.rs", TEN);

        remove_line_ranges(&file, &[(5, 6), (2, 6), (3, 4), (1, 1)]).unwrap();

        assert_eq!(std::fs::read(&file).unwrap(), b"l7\nl8\nl9\nl10\n");
    }

    #[test]
    fn remove_line_ranges_refusals__report_reason_and_leave_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_bytes: &[u8] = b"a\n\xff\n";
        let bad = temp_file(&tmp, "bad.rs", bad_bytes);
        let err = remove_line_ranges(&bad, &[(1, 1)]).unwrap_err().to_string();
        assert!(err.contains("not valid UTF-8"), "got {err}");
        assert!(err.contains("bad.rs"), "got {err}");
        assert_eq!(std::fs::read(&bad).unwrap(), bad_bytes);

        let short_bytes: &[u8] = b"a\nb\n";
        let short = temp_file(&tmp, "short.rs", short_bytes);
        let err = remove_line_ranges(&short, &[(1, 1), (3, 3)])
            .unwrap_err()
            .to_string();
        assert!(err.contains("outside file"), "got {err}");
        assert_eq!(std::fs::read(&short).unwrap(), short_bytes);
    }

    #[test]
    fn count_overlapping_ranges__ignores_adjacent() {
        assert_eq!(count_overlapping_ranges(&[(1, 2), (3, 4)]), 0);
        assert_eq!(count_overlapping_ranges(&[(3, 4), (2, 6)]), 1);
        assert_eq!(count_overlapping_ranges(&[(1, 3), (3, 5), (5, 5)]), 2);
    }

    #[test]
    fn empty_json_envelope_is_parseable_schema_version_1() {
        let envelope = DeadCodeJsonEnvelope {
            schema_version: 1,
            threshold: 0.75,
            limit: 50,
            include_traits: false,
            include_tests: false,
            include_vendor: false,
            truncated: false,
            finding_count: 0,
            findings: vec![],
            heuristic_note: DEAD_CODE_HEURISTIC_NOTE.to_string(),
            call_graph_state: CallGraphState::Complete,
            test_links_missing: false,
        };
        let text = serde_json::to_string_pretty(&envelope).expect("serialize");
        let v: serde_json::Value = serde_json::from_str(&text).expect("parse");
        assert_eq!(v["schemaVersion"], 1);
        assert_eq!(v["includeTests"], false);
        assert_eq!(v["includeVendor"], false);
        assert_eq!(v["findingCount"], 0);
        assert_eq!(v["truncated"], false);
        assert_eq!(v["callGraphState"], "complete");
        assert!(v["findings"].as_array().expect("array").is_empty());
        assert!(v["heuristicNote"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn truncated_flag_from_overfetch_honesty() {
        // scan_repo short-circuits at its arg — honest truncated requires
        // overfetch (limit+1) then len > limit (C2).
        let limit = 2usize;
        let overfetch_len = 3usize; // would come from scan_repo(limit + 1)
        let truncated = overfetch_len > limit;
        let finding_count = overfetch_len.min(limit);
        assert!(truncated);
        assert_eq!(finding_count, 2);

        let findings: Vec<DeadCodeFinding> = (0..finding_count)
            .map(|i| DeadCodeFinding {
                symbol_name: format!("s{i}"),
                file_path: std::path::PathBuf::from(format!("src/f{i}.rs")),
                confidence: 0.9 - (i as f64 * 0.01),
                factors: vec![],
                recommendation: "review".into(),
                line_start: Some(1),
                line_end: Some(2),
            })
            .collect();
        let envelope = DeadCodeJsonEnvelope {
            schema_version: 1,
            threshold: 0.75,
            limit,
            include_traits: false,
            include_tests: false,
            include_vendor: false,
            truncated,
            finding_count: findings.len(),
            findings,
            heuristic_note: DEAD_CODE_HEURISTIC_NOTE.to_string(),
            call_graph_state: CallGraphState::Complete,
            test_links_missing: false,
        };
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&envelope).unwrap()).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["findingCount"], 2);
        assert_eq!(v["findings"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn mixed_factors_serde_shape_in_envelope() {
        use crate::impact::packet::ConfidenceFactor;
        // C3: unit factors → camelCase strings; GitInactive → nested object.
        let findings = vec![DeadCodeFinding {
            symbol_name: "unused".into(),
            file_path: std::path::PathBuf::from("src/u.rs"),
            confidence: 0.81,
            factors: vec![
                ConfidenceFactor::NoTestCoverage,
                ConfidenceFactor::GitInactive {
                    days_since_last_commit: 42,
                },
                ConfidenceFactor::UnreachableFromEntrypoints,
            ],
            recommendation: "review".into(),
            line_start: Some(10),
            line_end: Some(20),
        }];
        let envelope = DeadCodeJsonEnvelope {
            schema_version: 1,
            threshold: 0.75,
            limit: 50,
            include_traits: false,
            include_tests: false,
            include_vendor: false,
            truncated: false,
            finding_count: findings.len(),
            findings,
            heuristic_note: DEAD_CODE_HEURISTIC_NOTE.to_string(),
            call_graph_state: CallGraphState::Complete,
            test_links_missing: false,
        };
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&envelope).unwrap()).unwrap();
        let factors = v["findings"][0]["factors"].as_array().expect("factors");
        assert!(
            factors.iter().any(|f| f.as_str() == Some("noTestCoverage")),
            "expected unit factor string, got {factors:?}"
        );
        assert!(
            factors
                .iter()
                .any(|f| f.as_str() == Some("unreachableFromEntrypoints")),
            "expected unit factor string, got {factors:?}"
        );
        let git = factors.iter().find(|f| f.get("gitInactive").is_some());
        assert!(
            git.is_some(),
            "expected gitInactive object, got {factors:?}"
        );
        assert_eq!(git.unwrap()["gitInactive"]["daysSinceLastCommit"], 42);
    }

    #[test]
    fn json_prune_rejected_before_storage() {
        // Early reject must not depend on repo layout / index.
        let err = execute_dead_code(
            0.75, 50, false, false, false, false, true, false, None, true,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("--prune") || err.contains("prune"),
            "expected prune reject, got {err}"
        );
    }

    #[test]
    fn json_explain_rejected_before_storage() {
        let err = execute_dead_code(
            0.75,
            50,
            false,
            false,
            false,
            false,
            false,
            false,
            Some("src/x.rs".into()),
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("--explain") || err.contains("explain"),
            "expected explain reject, got {err}"
        );
    }
}
