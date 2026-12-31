use super::{
    MappingFreshness, PlanSource, VerificationPlan, VerificationStep, VerifyScope,
    build_empty_changes_plan, build_plan_with_scope, classify_test_mapping_freshness,
    format_fallback_reason, refuse_plan,
};
use crate::config::model::VerifyConfig;
use crate::impact::packet::ImpactPacket;
use crate::policy::rules::Rules;
use crate::verify::predict::PredictedFile;
use crate::verify::timeouts::DEFAULT_AUTO_TIMEOUT_SECS;
use std::path::Path;

use super::ecosystem::{FastEcosystem, NO_PLANNER_TRIGGER};
use super::embedded::{self, EmbeddedDecision};
use super::non_code::{
    all_non_code_cheap, any_include_str_material, any_packaging_or_bump_script,
    is_document_or_image, is_git_ignore_file, is_legacy_material_path, is_non_code_cheap_path,
    is_packaging_or_bump_script, normalize_cheap_path, union_include_str_material_stems,
};
use super::shared_infra::touches_shared_infra;

/// nextest `test()` stem injected when packaging templates or bump scripts change.
#[cfg(any(windows, target_os = "linux"))]
#[path = "bounded_mapping.rs"]
mod bounded_mapping;

const BUMP_MANIFESTS_STEM: &str = "bump_manifests";

/// The path of a change, and the one it was renamed from.
fn both_paths(change: &crate::impact::packet::ChangedFile) -> impl Iterator<Item = &Path> {
    std::iter::once(change.path.as_path()).chain(change.old_path.as_deref())
}

/// 0874: the changed files of a Rust run that no check of the fast plan covers:
/// no document or image, no file type the fast check knows, and none that Rust
/// code reads. The run passes all the same, and names them. The sources are read
/// only when there is such a file.
pub(crate) fn paths_not_examined(repo_root: &Path, packet: &ImpactPacket) -> Vec<String> {
    let candidates: Vec<String> = packet
        .changes
        .iter()
        .flat_map(both_paths)
        .filter(|path| {
            // A known type is mapped to tests or refused, but not below `docs/`.
            !is_document_or_image(path)
                && (!is_legacy_material_path(path) || is_non_code_cheap_path(path))
                && !is_packaging_or_bump_script(path)
        })
        .map(normalize_cheap_path)
        .collect();
    embedded::decide(repo_root, &candidates, |_| false)
        .no_dependency
        .into_iter()
        .collect()
}

/// Query `test_mapping` for the test files that cover the changed source
/// files. Returns a sorted, deduplicated list of nextest `test()` stems.
/// Integration-test paths keep the filename stem (`cli_scan` from
/// `tests/integration/cli_scan.rs`); in-file product-path tests use the
/// test function name so `test(boundary)` is not an empty filter.
///
/// Returns `None` (meaning "cannot scope") when:
/// - the connection is not available
/// - the `test_mapping` table doesn't exist or is empty
/// - no mappings are found for any changed file
///
/// Callers decide refuse vs allow-full-fallback; this helper only selects stems.
pub(crate) fn query_scoped_test_files(
    conn: &rusqlite::Connection,
    packet: &ImpactPacket,
) -> Option<Vec<String>> {
    let total: i64 = conn
        .query_row("SELECT count(*) FROM test_mapping", [], |row| row.get(0))
        .unwrap_or(0);
    if total == 0 {
        return None;
    }

    let mut test_files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for change in &packet.changes {
        let path_str = change.path.to_string_lossy().replace('\\', "/");
        let file_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM project_files WHERE file_path = ?1",
                [&path_str],
                |row| row.get(0),
            )
            .ok();
        let Some(fid) = file_id else {
            continue;
        };
        let rows = scoped_test_file_rows(conn, fid)?;
        for (file_path, symbol_name) in rows {
            test_files.extend(mapping_row_names(&file_path, symbol_name));
        }
    }

    if test_files.is_empty() {
        None
    } else {
        Some(test_files.into_iter().collect())
    }
}

/// The nextest names of a linked test. None for a test that is not Rust, such as a
/// script test: nextest cannot run it.
pub(super) fn mapping_row_names(path: &str, symbol_name: Option<String>) -> Vec<String> {
    if !path.ends_with(".rs") {
        return Vec::new();
    }
    let is_test_file = crate::index::test_mapping::is_test_path(path);
    let stem = is_test_file.then(|| test_file_to_nextest_stem(path));
    let symbol = symbol_name
        .filter(|name| !name.is_empty())
        .filter(|_| !is_test_file || !module_follows_file(path, None));
    stem.flatten().into_iter().chain(symbol).collect()
}

/// `(file_path, test symbol_name)`. Falls back to path-only when hermetic
/// fixtures omit `project_symbols` (LEFT JOIN would fail to prepare).
fn scoped_test_file_rows(
    conn: &rusqlite::Connection,
    tested_file_id: i64,
) -> Option<Vec<(String, Option<String>)>> {
    let mut joined = match conn.prepare(
        "SELECT pf.file_path, ps.symbol_name \
         FROM test_mapping tm \
         JOIN project_files pf ON tm.test_file_id = pf.id \
         LEFT JOIN project_symbols ps ON tm.test_symbol_id = ps.id \
         WHERE tm.tested_file_id = ?1",
    ) {
        Ok(stmt) => stmt,
        Err(_) => {
            let mut stmt = conn
                .prepare(
                    "SELECT pf.file_path \
                     FROM test_mapping tm \
                     JOIN project_files pf ON tm.test_file_id = pf.id \
                     WHERE tm.tested_file_id = ?1",
                )
                .ok()?;
            let rows = stmt
                .query_map([tested_file_id], |row| row.get::<_, String>(0))
                .ok()?;
            return Some(rows.flatten().map(|p| (p, None)).collect());
        }
    };
    let rows = joined
        .query_map([tested_file_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .ok()?;
    Some(rows.flatten().collect())
}

/// The nextest `test()` name that selects the tests of a test file. nextest
/// matches it anywhere in the full test path.
///
/// - `tests/integration/cli_scan.rs` gives `cli_scan`.
/// - `src/plan/tests.rs` gives `plan::tests::`. The bare `tests` would match
///   every test below any module called `tests`.
/// - `src/plan/state_tests.rs` gives `plan::state`, which matches the module
///   `state_tests` as well as a module `tests` inside `state`.
/// - `tests/common/mod.rs` gives `common::`.
pub(crate) fn test_file_to_nextest_stem(path: &str) -> Option<String> {
    let normalized = path.replace('\\', "/");
    let mut folders: Vec<&str> = normalized.split('/').collect();
    let file_name = folders.pop()?;
    let stem = file_name.strip_suffix(".rs").unwrap_or(file_name);
    if stem.is_empty() {
        return None;
    }
    let in_src = folders.contains(&"src");
    let module = match stem {
        "mod" => folders.pop().unwrap_or(stem),
        _ => stem,
    };
    // `src/`, and outside it `tests/` and the folder of a test program below
    // it, are roots and not modules.
    let roots = match folders.iter().rposition(|folder| *folder == "tests") {
        Some(tests) if !in_src => tests + 2,
        _ => 0,
    };
    let parent = folders
        .last()
        .copied()
        .filter(|folder| *folder != "src" && folders.len() > roots);
    let base = module
        .strip_suffix("_tests")
        .or_else(|| module.strip_suffix("_test"))
        .filter(|base| !base.is_empty());
    Some(match (parent, base) {
        (Some(parent), _) if matches!(module, "tests" | "test") => format!("{parent}::{module}::"),
        (Some(parent), Some(base)) if in_src => format!("{parent}::{base}"),
        _ if stem == "mod" && module != "tests" => format!("{module}::"),
        _ => module.to_string(),
    })
}

/// A changed file, or a renamed file under its old name, that is no test file.
fn is_product_change(change: &crate::impact::packet::ChangedFile) -> bool {
    std::iter::once(&change.path)
        .chain(&change.old_path)
        .any(|path| !crate::index::test_mapping::is_test_path(&path.to_string_lossy()))
}

/// Introduces the changed test files whose tests do not all run, at the end of
/// the description of the nextest step or of a refusal.
const NOT_RUN: &str = "changed test files with tests that are not known to run (ignored, outside the nextest default filter, or not readable): ";

/// Introduces the changed Rust sources for which no test is known, in the
/// description of the nextest step. It stands before [`NOT_RUN`].
const NO_KNOWN_TEST: &str = "changed sources with no known test: ";

/// The changed Rust sources of a fast plan for which no test is known.
pub(crate) fn changed_sources_without_tests(plan: &VerificationPlan) -> Vec<String> {
    plan.steps
        .iter()
        .filter_map(|step| step.description.split_once(NO_KNOWN_TEST))
        .map(|(_, rest)| {
            rest.split_once(NOT_RUN)
                .map_or(rest, |(files, _)| files.trim_end_matches("; "))
        })
        .flat_map(|files| files.split(", "))
        .map(str::to_string)
        .collect()
}

/// A changed file that is named when no test is known for it. Test files are
/// reported through [`NOT_RUN`], and `docs/` and `packaging/` are not code.
fn is_rust_source(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "rs")
        && !crate::index::test_mapping::is_test_path(&path.to_string_lossy())
        && !is_non_code_cheap_path(path)
}

/// The changed test files of a fast plan whose tests do not all run.
pub(crate) fn changed_tests_not_run(plan: &VerificationPlan) -> Vec<String> {
    plan.steps
        .iter()
        .filter_map(|step| step.description.split_once(NOT_RUN))
        .flat_map(|(_, files)| files.split(", "))
        .map(str::to_string)
        .collect()
}

/// What the scoped command does with the tests of a changed Rust file.
#[derive(Debug, Default)]
struct ChangedTests {
    /// nextest names that select its tests. Empty when none is known to run.
    names: Vec<String>,
    /// It is a test file, and some of its tests are ignored, outside the nextest
    /// `default-filter`, or cannot be read.
    left_out: bool,
}

/// A change to a test runs that test, whatever `test_mapping` knows about it: the
/// index may not hold a test that was just added to a product file.
fn changed_tests(path: &Path, repo_root: &Path) -> ChangedTests {
    let Some(name) = path.to_str() else {
        return ChangedTests::default();
    };
    if !name.ends_with(".rs") {
        return ChangedTests::default();
    }
    let is_test_file = crate::index::test_mapping::is_test_path(name);
    let unreadable = ChangedTests {
        names: Vec::new(),
        left_out: is_test_file,
    };
    let content = match std::fs::read_to_string(repo_root.join(path)) {
        Ok(content) => content,
        // A deleted file has no tests.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ChangedTests::default();
        }
        Err(_) => return unreadable,
    };
    let Some((functions, mut left_out)) = embedded::test_function_names(&content, name) else {
        return unreadable;
    };
    let all = functions.len();
    let runnable: Vec<String> = match default_filter(repo_root) {
        DefaultFilter::None => functions,
        DefaultFilter::ExcludesSuffix(suffix) => functions
            .into_iter()
            .filter(|function| !function.ends_with(&suffix))
            .collect(),
        DefaultFilter::Unknown => Vec::new(),
    };
    left_out |= runnable.len() < all;
    let names = if runnable.is_empty()
        || !is_test_file
        || !module_follows_file(name, Some(repo_root))
        || is_loaded_by_path(name, repo_root)
    {
        runnable
    } else {
        test_file_to_nextest_stem(name).into_iter().collect()
    };
    ChangedTests {
        names,
        left_out: left_out && is_test_file,
    }
}

/// What the `default-filter` of nextest leaves out. nextest applies it on top
/// of the filter of the scoped command.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DefaultFilter {
    None,
    /// `not (test(/__slow$/))`
    ExcludesSuffix(String),
    /// Any other filter. Nothing can be said about a single test.
    Unknown,
}

fn default_filter(repo_root: &Path) -> DefaultFilter {
    match std::fs::read_to_string(repo_root.join(".config/nextest.toml")) {
        Ok(config) => {
            // The test command names no profile, so this variable selects it.
            let profile = std::env::var("NEXTEST_PROFILE").unwrap_or_default();
            parse_default_filter(&config, &profile)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => DefaultFilter::None,
        Err(_) => DefaultFilter::Unknown,
    }
}

/// `profile` is the selected profile; empty for `default`, from which the others
/// inherit.
pub(super) fn parse_default_filter(config: &str, profile: &str) -> DefaultFilter {
    let Ok(config) = toml::from_str::<toml::Value>(config) else {
        return DefaultFilter::Unknown;
    };
    let table = |name: &str| config.get("profile").and_then(|p| p.get(name));
    let profiles: Vec<_> = [profile, "default"].into_iter().filter_map(table).collect();
    let is_unclear = |profile: &&toml::Value| {
        profile.get("inherits").is_some()
            || profile
                .get("overrides")
                .and_then(toml::Value::as_array)
                .is_some_and(|all| all.iter().any(|o| o.get("default-filter").is_some()))
    };
    if profiles.iter().any(is_unclear) {
        return DefaultFilter::Unknown;
    }
    let Some(filter) = profiles.iter().find_map(|p| p.get("default-filter")) else {
        return DefaultFilter::None;
    };
    let compact: String = filter
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let suffix = compact
        .strip_prefix("not(test(/")
        .and_then(|rest| rest.strip_suffix("$/))"))
        .or_else(|| {
            compact
                .strip_prefix("nottest(/")
                .and_then(|rest| rest.strip_suffix("$/)"))
        })
        .filter(|suffix| !suffix.is_empty())
        .filter(|suffix| {
            suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    match suffix {
        Some(suffix) => DefaultFilter::ExcludesSuffix(suffix.to_string()),
        None => DefaultFilter::Unknown,
    }
}

/// True when a Rust file in the same folder or the one above names this file in a
/// `#[path]` attribute, so that its module can have any name.
fn is_loaded_by_path(path: &str, repo_root: &Path) -> bool {
    let file = repo_root.join(path);
    let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    let names_file = |line: &str| {
        let line = line.trim_start();
        line.starts_with("#[path")
            && (line.contains(&format!("\"{name}\"")) || line.contains(&format!("/{name}\"")))
    };
    file.ancestors()
        .skip(1)
        .take(2)
        .filter(|folder| folder.starts_with(repo_root))
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|entry| entry.extension().is_some_and(|extension| extension == "rs"))
        .filter_map(|entry| std::fs::read_to_string(entry).ok())
        .any(|content| content.lines().any(names_file))
}

/// False when the module of a Rust test file cannot be told from its path: the
/// file can be a test program of its own (`tests/api.rs`), whose name is not
/// part of the test path, or be loaded under another name (`#[path]`, usual for
/// `state_tests.rs`). Then only the names of its functions select its tests.
fn module_follows_file(path: &str, repo_root: Option<&Path>) -> bool {
    let normalized = path.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let Some((file, folders)) = parts.split_last() else {
        return false;
    };
    if folders.contains(&"src") {
        // A crate can stand below a folder called `src`.
        let below_crate = repo_root.is_some_and(|root| {
            folders
                .iter()
                .enumerate()
                .filter(|(_, folder)| **folder == "tests")
                .any(|(at, _)| {
                    root.join(folders[..at].join("/"))
                        .join("Cargo.toml")
                        .is_file()
                })
        });
        return !below_crate && !file.ends_with("_tests.rs") && !file.ends_with("_test.rs");
    }
    // `tests/api.rs` and `tests/api/main.rs` are programs for Cargo.
    let Some(tests) = folders.iter().rposition(|folder| *folder == "tests") else {
        return false;
    };
    if tests + 1 == folders.len() || matches!(*file, "main.rs" | "tests.rs" | "test.rs") {
        return false;
    }
    // Another file below `tests/` is a module when a `main.rs` stands above it.
    repo_root.is_none_or(|root| {
        (tests + 2..=folders.len()).any(|end| {
            root.join(folders[..end].join("/"))
                .join("main.rs")
                .is_file()
        })
    })
}

/// Longest test command that is started. Windows allows 32,767 characters for a
/// command line, with the path of the program; Linux 131,072 bytes for one
/// argument.
pub(super) const MAX_TEST_COMMAND_BYTES: usize = if cfg!(windows) { 32_000 } else { 120_000 };

/// Shorten a selection that does not fit on a command line. `test()` matches a
/// part of a name, so a name that contains another selected name adds nothing.
/// Returns the length of the command when it is still too long.
fn fit_on_command_line(stems: &mut Vec<String>) -> Result<(), usize> {
    if build_scoped_nextest_command(stems).len() <= MAX_TEST_COMMAND_BYTES {
        return Ok(());
    }
    let all = std::mem::take(stems);
    *stems = all
        .iter()
        .filter(|name| {
            !all.iter()
                .any(|other| other != *name && name.contains(other.as_str()))
        })
        .cloned()
        .collect();
    match build_scoped_nextest_command(stems).len() {
        length if length > MAX_TEST_COMMAND_BYTES => Err(length),
        _ => Ok(()),
    }
}

/// Build a scoped nextest command using filterset predicates for the given
/// test file stems. Uses `test()` with the default contains matcher.
///
/// The command carries the same feature/target resolution as the scoped
/// clippy step (`--workspace --all-features`) so cargo does not recompile the
/// dependency graph between clippy and nextest. The filterset still scopes
/// which tests run.
///
/// Example: `cargo nextest run --workspace --all-features -E 'test(cli_scan) + test(dead_code_prune)'`
pub(crate) fn build_scoped_nextest_command(test_stems: &[String]) -> String {
    let filtersets: Vec<String> = test_stems.iter().map(|s| format!("test({})", s)).collect();
    format!(
        "cargo nextest run --workspace --all-features -E '{}'",
        filtersets.join(" + ")
    )
}

/// Build a scoped test plan using `test_mapping` to run only the tests that
/// cover the changed files.
///
/// Classifier order under `--scope fast` (load-bearing, 0135 + 0145 + 0203):
/// 1. **SharedInfra** → full suite + announce
/// 2. **NonCodeCheap** → all paths match cheap globs (docs/CHANGELOG/packaging
///    / bump scripts); skip freshness; A2 inject `bump_manifests` or fmt+clippy
/// 3. **EmptyChanges** → cheap fmt+clippy when Rust detected (no nextest);
///    non-Rust → zero steps, still pass
///    (Live-empty working tree short-circuits in `commands/verify` before
///    this builder — not here, so plan unit tests stay hermetic.)
/// 4. **Freshness gate** (before trusting stems): HeadMismatch auto-repairs
///    once without `--auto-index`; Empty / PacketHeadMissing need the flag
/// 5. **ScopedOk** → stems from a non-stale mapping → 3-step scoped plan;
///    union `bump_manifests` when any packaging / bump-script path (P7)
/// 6. **MappingRefuse** → no stems / no conn (unless `allow_full_fallback` → full + announce)
///
/// Spec B7/0145: non-empty mapping + head mismatch never silent ScopedOk on
/// stems alone; HeadMismatch attempts one bounded repair first.
///
/// `conn` is the SQLite connection from the storage manager. When `None` and
/// changes exist, scoped selection is impossible → MappingRefuse (or full if allow).
///
/// `layout` provides the analysis root (`layout.root`) and shared state home
/// (`layout.state_dir`) so auto-index opens the same DB as verify (0108).
#[allow(clippy::too_many_arguments)]
pub fn build_plan_scoped(
    packet: &ImpactPacket,
    rules: &Rules,
    predicted: &[PredictedFile],
    config: &VerifyConfig,
    profile: &crate::platform::repository::RepositoryProfile,
    scope: VerifyScope,
    conn: Option<&rusqlite::Connection>,
    layout: &crate::state::layout::Layout,
) -> VerificationPlan {
    build_plan_scoped_with_options(
        packet, rules, predicted, config, profile, scope, conn, layout, false, false,
    )
}

/// Internal entry point that also accepts `auto_index` and `allow_full_fallback`.
///
/// Freshness-aware repair (0145):
/// - **HeadMismatch** → one bounded incremental repair **without** requiring
///   `--auto-index`, then re-classify; still not Ok → refuse.
/// - **Empty** → repair only with `--auto-index`; still empty → refuse.
/// - **PacketHeadMissing** → repair only with `--auto-index`.
///
/// On still-cannot-scope, **refuses** unless `allow_full_fallback`.
#[allow(clippy::too_many_arguments)]
pub fn build_plan_scoped_with_options(
    packet: &ImpactPacket,
    rules: &Rules,
    predicted: &[PredictedFile],
    config: &VerifyConfig,
    profile: &crate::platform::repository::RepositoryProfile,
    scope: VerifyScope,
    conn: Option<&rusqlite::Connection>,
    layout: &crate::state::layout::Layout,
    auto_index: bool,
    allow_full_fallback: bool,
) -> VerificationPlan {
    build_plan_scoped_with_rust_crates(
        packet,
        rules,
        predicted,
        config,
        profile,
        scope,
        conn,
        layout,
        auto_index,
        allow_full_fallback,
        None,
    )
}

/// A fast decision that needs no state, or proof that the SQL lane must decide.
pub(crate) enum FastPlanPrefix {
    Terminal(VerificationPlan),
    Deferred,
    Mapping(FastMappingContinuation),
}

pub(crate) struct FastMappingContinuation {
    emb: EmbeddedDecision,
    has_source: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn classify_fast_plan_prefix(
    packet: &ImpactPacket,
    rules: &Rules,
    predicted: &[PredictedFile],
    config: &VerifyConfig,
    profile: &crate::platform::repository::RepositoryProfile,
    repo_root: &std::path::Path,
    allow_full_fallback: bool,
    refusal_only: bool,
    rust_crates: Option<embedded::RustCrates>,
) -> FastPlanPrefix {
    let scope = VerifyScope::Fast;
    // A broken root manifest is an execution precondition, not a discovery
    // failure. Preserve the empty-packet contract and root-based profile; this
    // guard precedes SharedInfra so malformed Cargo.toml cannot become a
    // zero-step full fallback. No manifest walk or profile injection occurs.
    if !packet.changes.is_empty()
        && profile.rust.is_none()
        && profile
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundCargoToml)
    {
        let class = if profile.warnings.iter().any(|warning| {
            matches!(
                warning,
                crate::platform::repository::DetectionWarning::UnreadableManifest(details) if details.starts_with("Cargo.toml:")
            )
        }) {
            "unreadable Cargo.toml"
        } else {
            "malformed Cargo.toml"
        };
        return FastPlanPrefix::Terminal(super::refuse_plan(&format!(
            "Rust detection inconclusive: {class}"
        )));
    }

    // None is the memoized NotNeeded state. Only execution owns the discovery
    // trigger; planning never turns it into a second directory walk.
    let detected = rust_crates.unwrap_or(embedded::RustCrates::Absent);
    if let embedded::RustCrates::Unknown(class) = detected
        && packet
            .changes
            .iter()
            .any(|change| !is_non_code_cheap_path(&change.path))
    {
        return FastPlanPrefix::Terminal(super::refuse_plan(&format!(
            "Rust detection inconclusive: {class}"
        )));
    }

    // 1. SharedInfra — justified full suite (unchanged from 0061).
    if touches_shared_infra(packet) {
        if refusal_only {
            return FastPlanPrefix::Deferred;
        }
        let mut plan =
            build_plan_with_scope(packet, rules, predicted, config, profile, scope, repo_root);
        plan.fallback_reason = Some(format_fallback_reason(
            "shared infrastructure touched",
            "running full",
        ));
        plan.refused = false;
        return FastPlanPrefix::Terminal(plan);
    }

    // 2. NonCodeCheap — all classified paths match cheap globs (docs /
    // CHANGELOG / packaging / bump scripts). Skip freshness and mapping.
    // `fallback_reason` stays None so JSON `scopeExecuted` remains `"fast"`.
    //
    // 0549: before trusting the cheap globs, look up whether a changed
    // non-source path is compiled into or read by Rust tests. A referenced
    // path contributes test function names; anything the lookup cannot
    // prove refuses (or runs full under `allow_full_fallback`).
    // The engine's own tree keeps the finer hand-written `INCLUDE_STR_MATERIAL`
    // table (0480/0483) for the cheap set; a file-level union would select
    // dozens of unrelated tests per README edit. Non-cheap paths (fixtures,
    // templates, data) are looked up everywhere, including this tree.
    let engine_tree = work_root_is_engine_tree(repo_root);
    let lookup_active = (profile.rust.is_some() || detected == embedded::RustCrates::Present)
        && !packet.changes.is_empty();
    let emb: EmbeddedDecision = if lookup_active {
        let candidates: Vec<String> = embedded::candidate_paths(packet)
            .into_iter()
            .filter(|p| !engine_tree || !is_non_code_cheap_path(Path::new(p)))
            .collect();
        embedded::decide(repo_root, &candidates, |p| {
            is_non_code_cheap_path(Path::new(p))
        })
    } else {
        EmbeddedDecision::default()
    };
    if detected == embedded::RustCrates::Present
        && !repo_root.join("Cargo.toml").is_file()
        && (!emb.stems.is_empty() || !emb.needs_mapping.is_empty())
    {
        return FastPlanPrefix::Terminal(super::refuse_plan(
            "Rust crates found only below the repo root (no root Cargo.toml); add a root workspace Cargo.toml or run verify from a checkout rooted at the crate",
        ));
    }
    if let Some(trigger) = &emb.refuse {
        if refusal_only && allow_full_fallback {
            return FastPlanPrefix::Deferred;
        }
        return FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
            trigger,
            allow_full_fallback,
            packet,
            rules,
            predicted,
            config,
            profile,
            scope,
            repo_root,
        ));
    }
    let non_rust_candidates: Vec<String> = if lookup_active {
        emb.no_dependency
            .iter()
            .filter(|path| !engine_tree || !is_non_code_cheap_path(Path::new(path)))
            .cloned()
            .collect()
    } else {
        embedded::candidate_paths(packet)
            .into_iter()
            .filter(|path| !engine_tree || !is_non_code_cheap_path(Path::new(path)))
            .collect()
    };
    let ecosystem = FastEcosystem::for_repository(profile, detected, repo_root);
    // 0840: a planner that takes `.gitignore` as a document must also keep it
    // when the scan of the sources stops at a bound or an unreadable file, as it
    // keeps README.md.
    let takes_git_ignore = matches!(
        ecosystem,
        Some(FastEcosystem::Deno | FastEcosystem::Python | FastEcosystem::Go | FastEcosystem::Node)
    );
    if !non_rust_candidates.is_empty() {
        let non_rust = super::decide_non_rust(repo_root, &non_rust_candidates, |path| {
            is_non_code_cheap_path(Path::new(path))
                || (takes_git_ignore && is_git_ignore_file(Path::new(path)))
        });
        if let Some(trigger) = non_rust.refuse {
            if refusal_only && allow_full_fallback {
                return FastPlanPrefix::Deferred;
            }
            return FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
                &trigger,
                allow_full_fallback,
                packet,
                rules,
                predicted,
                config,
                profile,
                scope,
                repo_root,
            ));
        }
    }
    let has_source = packet
        .changes
        .iter()
        .any(|c| embedded::is_source_path(&c.path));
    let pure_non_source = !packet.changes.is_empty() && !has_source;
    let pure_non_legacy = pure_non_source
        && packet
            .changes
            .iter()
            .all(|change| !is_legacy_material_path(&change.path));
    // Gate2 P1-1: an unreferenced path that the pre-0549 definition treated as
    // material (nested `Cargo.toml`, `.json`/`.yaml`/`.sql` fixtures, ...) must
    // keep reaching the mapping gate (refuse), never become a fmt+clippy pass.
    let legacy_unreferenced: Vec<&str> = emb
        .no_dependency
        .iter()
        .filter(|p| !is_non_code_cheap_path(Path::new(p)) && is_legacy_material_path(Path::new(p)))
        .map(String::as_str)
        .collect();
    if !legacy_unreferenced.is_empty() {
        if refusal_only && allow_full_fallback {
            return FastPlanPrefix::Deferred;
        }
        return FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
            &format!(
                "unreferenced legacy-material path(s): {}",
                legacy_unreferenced.join(", ")
            ),
            allow_full_fallback,
            packet,
            rules,
            predicted,
            config,
            profile,
            scope,
            repo_root,
        ));
    }
    let non_code_cheap = match ecosystem {
        Some(FastEcosystem::Deno) => {
            emb.needs_mapping.is_empty() && super::deno::only_cheap_docs(packet)
        }
        Some(FastEcosystem::Python) => {
            emb.needs_mapping.is_empty() && super::python::only_cheap_docs(packet)
        }
        Some(FastEcosystem::Go) => {
            emb.needs_mapping.is_empty() && super::go::only_cheap_docs(packet)
        }
        Some(FastEcosystem::Node) => {
            emb.needs_mapping.is_empty() && super::node::only_cheap_docs(packet)
        }
        // 0874: without a planner documents and images pass without a check, and
        // nothing else does. Packaging templates keep their own step (0203).
        None if !packet
            .changes
            .iter()
            .flat_map(both_paths)
            .all(|path| is_document_or_image(path) || is_packaging_or_bump_script(path)) =>
        {
            false
        }
        None if !packet.changes.is_empty()
            && packet
                .changes
                .iter()
                .flat_map(both_paths)
                .all(is_document_or_image) =>
        {
            emb.needs_mapping.is_empty()
        }
        _ => {
            emb.needs_mapping.is_empty()
                && (all_non_code_cheap(packet)
                    || (lookup_active
                        && pure_non_source
                        && legacy_unreferenced.is_empty()
                        && (!engine_tree || !emb.stems.is_empty()))
                    || (!lookup_active && pure_non_legacy))
        }
    };
    if non_code_cheap {
        if refusal_only {
            return FastPlanPrefix::Deferred;
        }
        return FastPlanPrefix::Terminal(build_non_code_cheap_plan(
            packet,
            profile,
            repo_root,
            config.suite_timeout_secs,
            &emb,
        ));
    }

    // 3. EmptyChanges — before stem query (query_scoped returns None for both
    // empty changes and no-mappings; cannot distinguish after the fact).
    // Profile-aware: only schedule cargo fmt/clippy when Rust is detected so
    // non-Rust / empty repos still exit 0 under --scope fast (Daily 5 honesty
    // without inventing a toolchain).
    // Note: live-clean trees with a non-empty *saved* packet are handled in
    // `commands/verify` (B1) so this packet-empty path stays pure.
    if packet.changes.is_empty() {
        if refusal_only {
            return FastPlanPrefix::Deferred;
        }
        return FastPlanPrefix::Terminal(build_empty_changes_plan(profile));
    }

    // The 0687 refusal: no fast planner for this repository. It applies when
    // `FastEcosystem::for_repository` is `None`, that is when the root has no
    // Rust profile, no discovered Rust crates, and no Deno, Python-only,
    // Go-only or Node-only project; every packet that reaches this point
    // would otherwise get a Cargo plan. The check runs ahead of the freshness
    // gate on purpose, since the answer does not depend on the index.
    // A `None` memo reads as `Absent`, so a repository with only nested crates
    // and an undiscovered memo is refused here as well; the text says
    // "at the repository root" so it stays true for that case. A Deno,
    // Python, Go or Node project is planned below, from the changed files
    // and the files on disk, without the index.
    match ecosystem {
        None => {
            if refusal_only && allow_full_fallback {
                return FastPlanPrefix::Deferred;
            }
            FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
                NO_PLANNER_TRIGGER,
                allow_full_fallback,
                packet,
                rules,
                predicted,
                config,
                profile,
                scope,
                repo_root,
            ))
        }
        Some(FastEcosystem::Cargo) => {
            FastPlanPrefix::Mapping(FastMappingContinuation { emb, has_source })
        }
        // Deno needs no index, no connection and no freshness gate: it returns
        // a finished plan. A non-refusing plan is `Deferred` only when
        // `refusal_only` is set (like NonCodeCheap and EmptyChanges); returning
        // `Deferred` otherwise would hit `unreachable!` in
        // `build_plan_scoped_with_rust_crates`.
        Some(FastEcosystem::Deno) => {
            match super::deno::plan_fast_steps(packet, profile, repo_root) {
                Ok(_) if refusal_only => FastPlanPrefix::Deferred,
                Ok(steps) => FastPlanPrefix::Terminal(VerificationPlan {
                    source: Some(PlanSource::AutoPolicy),
                    steps,
                    fallback_reason: None,
                    refused: false,
                }),
                Err(_) if refusal_only && allow_full_fallback => FastPlanPrefix::Deferred,
                Err(trigger) => FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
                    &trigger,
                    allow_full_fallback,
                    packet,
                    rules,
                    predicted,
                    config,
                    profile,
                    scope,
                    repo_root,
                )),
            }
        }
        Some(FastEcosystem::Python) => match super::python::plan_fast_steps(packet, repo_root) {
            Ok(_) if refusal_only => FastPlanPrefix::Deferred,
            Ok(steps) => FastPlanPrefix::Terminal(VerificationPlan {
                source: Some(PlanSource::AutoPolicy),
                steps,
                fallback_reason: None,
                refused: false,
            }),
            Err(_) if refusal_only && allow_full_fallback => FastPlanPrefix::Deferred,
            Err(trigger) => FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
                &trigger,
                allow_full_fallback,
                packet,
                rules,
                predicted,
                config,
                profile,
                scope,
                repo_root,
            )),
        },
        Some(FastEcosystem::Go) => match super::go::plan_fast_steps(packet, repo_root) {
            Ok(_) if refusal_only => FastPlanPrefix::Deferred,
            Ok(steps) => FastPlanPrefix::Terminal(VerificationPlan {
                source: Some(PlanSource::AutoPolicy),
                steps,
                fallback_reason: None,
                refused: false,
            }),
            Err(_) if refusal_only && allow_full_fallback => FastPlanPrefix::Deferred,
            Err(trigger) => FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
                &trigger,
                allow_full_fallback,
                packet,
                rules,
                predicted,
                config,
                profile,
                scope,
                repo_root,
            )),
        },
        Some(FastEcosystem::Node) => match super::node::plan_fast_steps(packet, repo_root) {
            Ok(_) if refusal_only => FastPlanPrefix::Deferred,
            Ok(steps) => FastPlanPrefix::Terminal(VerificationPlan {
                source: Some(PlanSource::AutoPolicy),
                steps,
                fallback_reason: None,
                refused: false,
            }),
            Err(_) if refusal_only && allow_full_fallback => FastPlanPrefix::Deferred,
            Err(trigger) => FastPlanPrefix::Terminal(mapping_cannot_scope_outcome(
                &trigger,
                allow_full_fallback,
                packet,
                rules,
                predicted,
                config,
                profile,
                scope,
                repo_root,
            )),
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_plan_scoped_with_rust_crates(
    packet: &ImpactPacket,
    rules: &Rules,
    predicted: &[PredictedFile],
    config: &VerifyConfig,
    profile: &crate::platform::repository::RepositoryProfile,
    scope: VerifyScope,
    conn: Option<&rusqlite::Connection>,
    layout: &crate::state::layout::Layout,
    auto_index: bool,
    allow_full_fallback: bool,
    rust_crates: Option<embedded::RustCrates>,
) -> VerificationPlan {
    let repo_root = layout.root.as_std_path();
    if !scope.is_fast() {
        // Explicit full request — no fallback announcement needed.
        return build_plan_with_scope(packet, rules, predicted, config, profile, scope, repo_root);
    }

    let FastMappingContinuation { emb, has_source } = match classify_fast_plan_prefix(
        packet,
        rules,
        predicted,
        config,
        profile,
        repo_root,
        allow_full_fallback,
        false,
        rust_crates,
    ) {
        FastPlanPrefix::Terminal(plan) => return plan,
        FastPlanPrefix::Deferred => unreachable!("ordinary planning constructs all plans"),
        FastPlanPrefix::Mapping(next) => next,
    };

    // 4. Freshness gate — must run before trusting stems.
    // HeadMismatch and LinksMissing auto-repair once (no flag). Empty still needs --auto-index.
    const EMPTY_REMEDIATION: &str =
        "test_mapping is empty; run `ledgerful index --incremental` or use `--auto-index`";
    const HEAD_LAG_REMEDIATION: &str =
        "test_mapping head_hash lags HEAD; run `ledgerful index --incremental`";
    const LINKS_REMEDIATION: &str =
        "test_mapping lacks the links of files indexed again; run `ledgerful index --incremental`";
    const UNVERIFIABLE_REMEDIATION: &str = "test_mapping freshness unverifiable; run `ledgerful index --incremental` or use `--auto-index`";

    // 0549 D3(d): production includers without inline tests are resolved
    // through `test_mapping` under the same freshness gate as changed code.
    let packet_for_mapping = packet;

    if let Some(c) = conn {
        let mut freshness = classify_test_mapping_freshness(c, packet_for_mapping);
        let should_repair = should_attempt_mapping_repair(freshness, auto_index);

        if should_repair {
            if let Err(e) = run_incremental_index_for_changed_files(packet, layout, config) {
                let class_hint = match freshness {
                    MappingFreshness::HeadMismatch => "test_mapping head_hash lags HEAD",
                    MappingFreshness::Empty => "test_mapping empty",
                    MappingFreshness::PacketHeadMissing => "test_mapping freshness unverifiable",
                    MappingFreshness::LinksMissing => "test_mapping lacks links",
                    MappingFreshness::Ok => "test_mapping",
                };
                let trigger = format!("auto-index failed ({e}); {class_hint}");
                return mapping_cannot_scope_outcome(
                    &trigger,
                    allow_full_fallback,
                    packet,
                    rules,
                    predicted,
                    config,
                    profile,
                    scope,
                    repo_root,
                );
            }
            freshness = classify_test_mapping_freshness(c, packet_for_mapping);
            if freshness == MappingFreshness::Ok {
                tracing::debug!("test_mapping freshness repaired; continuing to stem query");
            }
        }

        if freshness != MappingFreshness::Ok {
            let remediation = match freshness {
                MappingFreshness::Empty => EMPTY_REMEDIATION,
                MappingFreshness::HeadMismatch => HEAD_LAG_REMEDIATION,
                MappingFreshness::PacketHeadMissing => UNVERIFIABLE_REMEDIATION,
                MappingFreshness::LinksMissing => LINKS_REMEDIATION,
                MappingFreshness::Ok => EMPTY_REMEDIATION, // unreachable
            };
            return mapping_cannot_scope_outcome(
                remediation,
                allow_full_fallback,
                packet,
                rules,
                predicted,
                config,
                profile,
                scope,
                repo_root,
            );
        }
        // Fresh — fall through to stem query.
    } else {
        // No conn + has changes → MappingRefuse (or allow full).
        return mapping_cannot_scope_outcome(
            "test_mapping unavailable (no database connection)",
            allow_full_fallback,
            packet,
            rules,
            predicted,
            config,
            profile,
            scope,
            repo_root,
        );
    }

    let decision = decide_fast_mapping(
        packet,
        FastMappingContinuation { emb, has_source },
        false,
        |packet| {
            Ok::<_, std::convert::Infallible>(conn.and_then(|c| query_scoped_test_files(c, packet)))
        },
    )
    .unwrap_or_else(|error| match error {})
    .expect("ordinary planning decides every mapping outcome");
    build_fast_mapping_plan(
        decision,
        packet,
        rules,
        predicted,
        config,
        profile,
        repo_root,
        allow_full_fallback,
    )
}

pub(crate) struct FastMappingDecision(MappingOutcome);

enum MappingOutcome {
    CannotScope(String),
    /// No link for the changed files. Enough when they are tests themselves.
    NoMapping {
        trigger: &'static str,
        emb: EmbeddedDecision,
    },
    Scoped {
        stems: Vec<String>,
        emb: EmbeddedDecision,
        /// Changed Rust sources without a link to a test.
        unlinked: Vec<std::path::PathBuf>,
    },
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn decide_fast_plan_with_qualified_mapping(
    continuation: FastMappingContinuation,
    packet: &ImpactPacket,
    refusal_only: bool,
    tx: &rusqlite::Transaction<'_>,
    expected_head: &str,
) -> Option<FastMappingDecision> {
    let mut mapping = bounded_mapping::BoundedMapping::new(tx, expected_head).ok()?;
    decide_fast_mapping(packet, continuation, refusal_only, |packet| {
        mapping.stems(packet.changes.iter().map(|change| change.path.as_path()))
    })
    .ok()?
}

fn decide_fast_mapping<E>(
    packet: &ImpactPacket,
    continuation: FastMappingContinuation,
    refusal_only: bool,
    mut lookup: impl FnMut(&ImpactPacket) -> Result<Option<Vec<String>>, E>,
) -> Result<Option<FastMappingDecision>, E> {
    let FastMappingContinuation { emb, has_source } = continuation;
    // 5. ScopedOk — stems only after non-stale gate passed.
    // P7: union `bump_manifests` when any packaging / bump-script path is in
    // the classified set (mixed src+packaging that already ScopedOk on src).
    // 0480: union `include_str!` cheap-doc stems the same way.
    // 0549 P1-2: every production includer must itself have mapped tests; a
    // sibling file's stems must not stand in for it.
    if has_source {
        let mut source_packet = packet.clone();
        source_packet
            .changes
            .retain(|change| embedded::is_source_path(&change.path));
        // A link of a changed test file says nothing about changed product code.
        if source_packet.changes.iter().any(is_product_change) {
            source_packet.changes.retain(is_product_change);
        }
        if lookup(&source_packet)?.is_none() {
            return Ok(Some(FastMappingDecision(MappingOutcome::NoMapping {
                trigger: "test_mapping has no mappings for changed source independently of embedded includers",
                emb,
            })));
        }
    }
    let mut includer_stems = Vec::new();
    for includer in &emb.needs_mapping {
        let single = ImpactPacket {
            changes: vec![crate::impact::packet::ChangedFile {
                path: std::path::PathBuf::from(includer),
                status: "Modified".to_string(),
                ..Default::default()
            }],
            head_hash: packet.head_hash.clone(),
            ..ImpactPacket::default()
        };
        if let Some(stems) = lookup(&single)? {
            includer_stems.extend(stems);
        } else {
            return Ok(Some(FastMappingDecision(MappingOutcome::CannotScope(
                format!("embedded path is read by {includer}, which has no test_mapping rows"),
            ))));
        }
    }
    // P1-1: embedded stems never stand in for unmapped changed source; the
    // code-change mapping must scope on its own before they are unioned.
    let mut scoped_stems = if has_source {
        lookup(packet)?
    } else if !includer_stems.is_empty() || !emb.stems.is_empty() {
        Some(Vec::new())
    } else {
        lookup(packet)?
    };
    if refusal_only && scoped_stems.is_some() {
        return Ok(None);
    }
    let mut unlinked = Vec::new();
    if scoped_stems.is_some() {
        for change in packet
            .changes
            .iter()
            .filter(|change| is_rust_source(&change.path))
        {
            let single = ImpactPacket {
                changes: vec![change.clone()],
                head_hash: packet.head_hash.clone(),
                ..ImpactPacket::default()
            };
            if lookup(&single)?.is_none() {
                unlinked.push(change.path.clone());
            }
        }
    }
    if let Some(stems) = scoped_stems.as_mut() {
        stems.extend(includer_stems);
        stems.extend(emb.stems.iter().cloned());
        stems.sort();
        stems.dedup();
    }
    let outcome = match scoped_stems {
        Some(stems) => MappingOutcome::Scoped {
            stems,
            emb,
            unlinked,
        },
        None => MappingOutcome::NoMapping {
            trigger: "test_mapping has no mappings for the changed files",
            emb,
        },
    };
    Ok(Some(FastMappingDecision(outcome)))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_fast_mapping_plan(
    decision: FastMappingDecision,
    packet: &ImpactPacket,
    rules: &Rules,
    predicted: &[PredictedFile],
    config: &VerifyConfig,
    profile: &crate::platform::repository::RepositoryProfile,
    repo_root: &Path,
    allow_full_fallback: bool,
) -> VerificationPlan {
    let mut own_stems = Vec::new();
    let mut not_run = Vec::new();
    let mut only_test_files = true;
    let mut every_test_file_runs = true;
    let mut files_with_tests: Vec<String> = Vec::new();
    for change in &packet.changes {
        let tests = changed_tests(&change.path, repo_root);
        if embedded::is_source_path(&change.path) {
            only_test_files &= !is_product_change(change);
            every_test_file_runs &= !tests.names.is_empty();
        }
        if tests.left_out {
            not_run.push(change.path.to_string_lossy().replace('\\', "/"));
        }
        if !tests.names.is_empty() {
            files_with_tests.push(change.path.to_string_lossy().replace('\\', "/"));
        }
        own_stems.extend(tests.names);
    }
    let cannot_run = |trigger: &str| {
        MappingOutcome::CannotScope(if not_run.is_empty() {
            trigger.to_string()
        } else {
            format!("{trigger}; {NOT_RUN}{}", not_run.join(", "))
        })
    };
    let outcome = match decision.0 {
        MappingOutcome::NoMapping { emb, .. }
            if only_test_files
                && every_test_file_runs
                && !own_stems.is_empty()
                && emb.needs_mapping.is_empty() =>
        {
            let stems = emb.stems.clone();
            MappingOutcome::Scoped {
                stems,
                emb,
                unlinked: Vec::new(),
            }
        }
        MappingOutcome::NoMapping { trigger, .. } => cannot_run(trigger),
        // A link of the test file leads to tests of other files.
        MappingOutcome::Scoped { emb, .. }
            if only_test_files
                && own_stems.is_empty()
                && !not_run.is_empty()
                && emb.stems.is_empty() =>
        {
            cannot_run("no changed test can run in the fast scope")
        }
        other => other,
    };
    match outcome {
        MappingOutcome::NoMapping { .. } => unreachable!("resolved above"),
        MappingOutcome::Scoped {
            mut stems,
            emb,
            unlinked,
        } => {
            stems.extend(own_stems);
            stems.sort();
            stems.dedup();
            let inject = union_cheap_inject_stems(packet, profile, repo_root, &mut stems);
            if let Err(length) = fit_on_command_line(&mut stems) {
                return mapping_cannot_scope_outcome(
                    &format!(
                        "too many tests to name on one command line ({} names, {length} bytes, limit {MAX_TEST_COMMAND_BYTES})",
                        stems.len()
                    ),
                    allow_full_fallback,
                    packet,
                    rules,
                    predicted,
                    config,
                    profile,
                    VerifyScope::Fast,
                    repo_root,
                );
            }
            let mut plan =
                build_fast_scoped_plan(packet, &stems, inject, config.suite_timeout_secs, &emb);
            let mut no_known_test: Vec<String> = unlinked
                .iter()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .filter(|path| {
                    !files_with_tests.iter().any(|tests| {
                        tests == path
                            || crate::index::test_mapping::is_module_of_test_file(path, tests)
                    })
                })
                .collect();
            no_known_test.sort();
            if let Some(step) = plan.steps.last_mut() {
                if !no_known_test.is_empty() {
                    step.description
                        .push_str(&format!("; {NO_KNOWN_TEST}{}", no_known_test.join(", ")));
                }
                if !not_run.is_empty() {
                    step.description
                        .push_str(&format!("; {NOT_RUN}{}", not_run.join(", ")));
                }
            }
            plan
        }
        MappingOutcome::CannotScope(trigger) => mapping_cannot_scope_outcome(
            &trigger,
            allow_full_fallback,
            packet,
            rules,
            predicted,
            config,
            profile,
            VerifyScope::Fast,
            repo_root,
        ),
    }
}
/// Shared outcome for mapping-cannot-scope: refuse by default, or 0061 full
/// execute + announce when `allow_full_fallback`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mapping_cannot_scope_outcome(
    trigger: &str,
    allow_full_fallback: bool,
    packet: &ImpactPacket,
    rules: &Rules,
    predicted: &[PredictedFile],
    config: &VerifyConfig,
    profile: &crate::platform::repository::RepositoryProfile,
    scope: VerifyScope,
    repo_root: &std::path::Path,
) -> VerificationPlan {
    if allow_full_fallback {
        let mut plan =
            build_plan_with_scope(packet, rules, predicted, config, profile, scope, repo_root);
        plan.fallback_reason = Some(format_fallback_reason(trigger, "running full"));
        plan.refused = false;
        plan
    } else {
        refuse_plan(trigger)
    }
}

/// True when `root` is the package tree this binary was compiled from.
/// A failed canonicalize does not inject and does not refuse.
fn work_root_is_engine_tree(root: &Path) -> bool {
    let Ok(work) = dunce::canonicalize(root) else {
        return false;
    };
    let Ok(engine) = dunce::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR"))) else {
        return false;
    };
    work == engine
}

fn build_non_code_cheap_plan(
    packet: &ImpactPacket,
    profile: &crate::platform::repository::RepositoryProfile,
    repo_root: &Path,
    suite: Option<u64>,
    emb: &EmbeddedDecision,
) -> VerificationPlan {
    let rust_steps: Vec<VerificationStep> = if profile.rust.is_some() {
        vec![
            VerificationStep {
                command: "cargo fmt --all -- --check".to_string(),
                timeout_secs: 60,
                description: "Non-code changes: format check (scoped tests N/A)".to_string(),
                shell: false,
                budget_source: None,
            },
            VerificationStep {
                command: "cargo clippy --all-targets --all-features -- -D warnings".to_string(),
                timeout_secs: DEFAULT_AUTO_TIMEOUT_SECS,
                description: "Non-code changes: lints (scoped tests N/A)".to_string(),
                shell: false,
                budget_source: None,
            },
        ]
    } else {
        Vec::new()
    };
    let mut stems: Vec<String> = Vec::new();
    let packaging = any_packaging_or_bump_script(packet);
    if packaging {
        stems.push(BUMP_MANIFESTS_STEM.to_string());
    }
    // Doc inject is engine-dogfood nextest stems. Rust must be detected and
    // the work root must be this binary's compile tree. The compare runs
    // before the mutating union. Packaging A2 still injects `bump_manifests`
    // without a rust profile and without the engine-tree check.
    let include_str = profile.rust.is_some()
        && work_root_is_engine_tree(repo_root)
        && any_include_str_material(packet);
    if include_str {
        union_include_str_material_stems(packet, &mut stems);
    }
    // 0549: lookup-derived test function names (any repo, not engine-only).
    stems.extend(emb.stems.iter().cloned());
    if packaging || include_str || !emb.stems.is_empty() {
        stems.sort();
        stems.dedup();
    }
    let nextest_step = (!stems.is_empty()).then(|| VerificationStep {
        command: build_scoped_nextest_command(&stems),
        timeout_secs: DEFAULT_AUTO_TIMEOUT_SECS,
        description: with_embedded_note(non_code_nextest_description(packaging, include_str), emb),
        shell: false,
        budget_source: None,
    });
    let mut steps: Vec<VerificationStep> = rust_steps.into_iter().chain(nextest_step).collect();
    // D4: unreferenced non-cheap paths are annotated, not silently ignored.
    let unreferenced: Vec<&str> = emb
        .no_dependency
        .iter()
        .filter(|p| !is_non_code_cheap_path(Path::new(p.as_str())))
        .map(String::as_str)
        .collect();
    if !unreferenced.is_empty()
        && let Some(first) = steps.first_mut()
    {
        first.description = format!(
            "{} (no direct include/read found by the lexical lookup for: {})",
            first.description,
            unreferenced.join(", ")
        );
    }
    if !emb.annotations.is_empty()
        && let Some(first) = steps.first_mut()
    {
        first
            .description
            .push_str(&format!(" ({})", emb.annotations.join("; ")));
    }
    for step in &mut steps {
        crate::verify::runner::stamp_auto_budget(step, suite);
    }
    VerificationPlan {
        source: Some(PlanSource::AutoPolicy),
        steps,
        fallback_reason: None,
        refused: false,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CheapInject {
    packaging: bool,
    include_str: bool,
}

/// Union packaging + `include_str!` cheap-doc stems into `stems`.
/// Doc stems require a Rust profile (engine-dogfood nextest). Packaging A2
/// still injects `bump_manifests` when `profile.rust` is None.
fn union_cheap_inject_stems(
    packet: &ImpactPacket,
    profile: &crate::platform::repository::RepositoryProfile,
    repo_root: &Path,
    stems: &mut Vec<String>,
) -> CheapInject {
    CheapInject {
        packaging: union_bump_manifests_if_needed(packet, stems),
        include_str: profile.rust.is_some()
            && work_root_is_engine_tree(repo_root)
            && union_include_str_material_stems(packet, stems),
    }
}

/// Union stem `bump_manifests` into `stems` when any classified path is
/// packaging or a bump script. Returns true when the stem was added (inject).
fn union_bump_manifests_if_needed(packet: &ImpactPacket, stems: &mut Vec<String>) -> bool {
    if !any_packaging_or_bump_script(packet) {
        return false;
    }
    if stems.iter().any(|s| s == BUMP_MANIFESTS_STEM) {
        return false;
    }
    stems.push(BUMP_MANIFESTS_STEM.to_string());
    stems.sort();
    stems.dedup();
    true
}

/// Append the lookup evidence (`path -> includer -> tests`) to a step description.
fn with_embedded_note(base: String, emb: &EmbeddedDecision) -> String {
    let mut description = base;
    if !emb.stems.is_empty() || !emb.needs_mapping.is_empty() {
        description.push_str(&format!(
            " plus embedded-material tests ({})",
            emb.evidence.join("; ")
        ));
    }
    let unreferenced: Vec<&str> = emb
        .no_dependency
        .iter()
        .filter(|path| !is_non_code_cheap_path(Path::new(path.as_str())))
        .map(String::as_str)
        .collect();
    if !unreferenced.is_empty() {
        description.push_str(&format!(
            " (no direct include/read found by the lexical lookup for: {})",
            unreferenced.join(", ")
        ));
    }
    if !emb.annotations.is_empty() {
        description.push_str(&format!(" ({})", emb.annotations.join("; ")));
    }
    description
}

fn non_code_nextest_description(packaging: bool, include_str: bool) -> String {
    match (packaging, include_str) {
        (true, true) => {
            "Non-code changes: packaging/scripts tests (bump_manifests) plus include_str embedded docs"
                .to_string()
        }
        (true, false) => {
            "Non-code changes: packaging/scripts tests (bump_manifests)".to_string()
        }
        (false, true) => "Non-code changes: include_str embedded docs tests".to_string(),
        (false, false) => "Non-code changes: scoped tests".to_string(),
    }
}

fn scoped_nextest_description(packet: &ImpactPacket, inject: CheapInject) -> String {
    match (inject.packaging, inject.include_str) {
        (true, true) => format!(
            "Scoped: tests covering {} changed file(s) plus packaging/scripts (bump_manifests) plus include_str embedded docs",
            packet.changes.len()
        ),
        (true, false) => format!(
            "Scoped: tests covering {} changed file(s) plus packaging/scripts (bump_manifests)",
            packet.changes.len()
        ),
        (false, true) => format!(
            "Scoped: tests covering {} changed file(s) plus include_str embedded docs",
            packet.changes.len()
        ),
        (false, false) => format!(
            "Scoped: tests covering {} changed file(s) via test_mapping",
            packet.changes.len()
        ),
    }
}

/// Plans the Cargo steps for a scoped fast run. Reached only on the Cargo
/// route (a Rust profile or a `Present` discovery memo): `classify_fast_plan_prefix`
/// plans a Deno project itself and refuses any other repository with no Rust
/// project before the mapping stage.
fn build_fast_scoped_plan(
    packet: &ImpactPacket,
    test_stems: &[String],
    inject: CheapInject,
    suite: Option<u64>,
    emb: &EmbeddedDecision,
) -> VerificationPlan {
    let scoped_cmd = build_scoped_nextest_command(test_stems);
    // Always include fmt + clippy in fast scope — they're cheap and
    // catch issues the test suite doesn't.
    //
    // fmt stays sequential before clippy. The fast path never runs a mutating
    // `cargo fmt` (without `--check`) concurrently with a build: a mutating fmt
    // rewrites .rs files in place, which would cause rustc/clippy torn reads,
    // spurious errors, and incremental-cache invalidation.
    let steps = vec![
        VerificationStep {
            command: "cargo fmt --all -- --check".to_string(),
            timeout_secs: 60,
            description: "Scoped: format check".to_string(),
            shell: false,
            budget_source: None,
        },
        VerificationStep {
            command: "cargo clippy --all-targets --all-features -- -D warnings".to_string(),
            timeout_secs: DEFAULT_AUTO_TIMEOUT_SECS,
            description: "Scoped: lints".to_string(),
            shell: false,
            budget_source: None,
        },
        VerificationStep {
            command: scoped_cmd,
            timeout_secs: DEFAULT_AUTO_TIMEOUT_SECS,
            description: with_embedded_note(scoped_nextest_description(packet, inject), emb),
            shell: false,
            budget_source: None,
        },
    ];
    let mut steps = steps;
    for step in &mut steps {
        crate::verify::runner::stamp_auto_budget(step, suite);
    }

    VerificationPlan {
        source: Some(PlanSource::AutoPolicy), // Scoped testing is always auto-policy derived
        steps,
        fallback_reason: None,
        refused: false,
    }
}

/// Returns true if the test_mapping table is empty or otherwise unusable for
/// the fast gate without repair. Thin wrapper over
/// [`classify_test_mapping_freshness`].
#[allow(dead_code)] // retained public-style API; production uses classify directly
pub(crate) fn is_test_mapping_stale(conn: &rusqlite::Connection, packet: &ImpactPacket) -> bool {
    matches!(
        classify_test_mapping_freshness(conn, packet),
        MappingFreshness::Empty
            | MappingFreshness::HeadMismatch
            | MappingFreshness::PacketHeadMissing
            | MappingFreshness::LinksMissing
    )
}

/// Whether the fast-scope freshness gate should attempt one bounded incremental
/// repair before re-classifying / refusing.
///
/// Behavior table (0145):
/// | freshness            | auto_index | attempt |
/// | Ok                   | *          | false   |
/// | HeadMismatch         | *          | true    |
/// | LinksMissing         | *          | true    |
/// | Empty                | false      | false   |
/// | Empty                | true       | true    |
/// | PacketHeadMissing    | false      | false   |
/// | PacketHeadMissing    | true       | true    |
pub(crate) fn should_attempt_mapping_repair(freshness: MappingFreshness, auto_index: bool) -> bool {
    match freshness {
        MappingFreshness::Ok => false,
        MappingFreshness::HeadMismatch | MappingFreshness::LinksMissing => true,
        MappingFreshness::Empty | MappingFreshness::PacketHeadMissing => auto_index,
    }
}

/// Run an incremental index for the analysis root. This delegates to the same
/// indexer used by `ledgerful index --incremental` but does not spawn a
/// separate CLI process.
///
/// Uses `layout.state_dir` for the DB (shared across linked worktrees) and
/// `layout.root` as the analysis root — never invents `Layout::new(repo_root)`.
///
/// `packet` only tells whether the links must be built; head_hash is **not**
/// written from it (trust store_index_metadata).
fn run_incremental_index_for_changed_files(
    packet: &ImpactPacket,
    layout: &crate::state::layout::Layout,
    config: &VerifyConfig,
) -> Result<(), String> {
    use crate::config::model::Config;
    use crate::index::ProjectIndexer;
    use crate::state::storage::StorageManager;

    let storage = StorageManager::init_with_layout(layout)
        .map_err(|e| format!("failed to open storage for auto-index: {e}"))?;

    let mut full_config = crate::config::load::load_config(layout).unwrap_or_else(|err| {
        tracing::warn!("Failed to load config for auto-index: {err}. Using defaults.");
        Config::default()
    });
    full_config.verify = config.clone();

    let mut indexer = ProjectIndexer::new(storage, layout.root.clone(), full_config);
    indexer
        .incremental_index()
        .map_err(|e| format!("incremental index failed: {e}"))?;
    // Indexing a file again deletes its links to tests (0719). An older release
    // left no note of that, so an empty table is built too.
    let conn = indexer.storage().get_connection();
    if matches!(
        classify_test_mapping_freshness(conn, packet),
        MappingFreshness::LinksMissing | MappingFreshness::Empty
    ) {
        indexer
            .extract_test_mappings()
            .map_err(|e| format!("links to tests could not be built: {e}"))?;
    }

    // Trust `store_index_metadata` from incremental_index (writes current git
    // HEAD). Do **not** overwrite with packet.head_hash — a stale packet head
    // would mark the mapping "fresh" against obsolete stems (0145 DoD-6).

    // Return ownership of storage so it is dropped cleanly.
    let _ = indexer.into_storage().shutdown();
    Ok(())
}

#[cfg(test)]
mod rust_detection_memo_tests {
    use super::*;
    use crate::impact::packet::ChangedFile;
    use crate::platform::repository::{RepositoryProfile, detect_repository};

    fn plan(
        root: &camino::Utf8Path,
        path: Option<&str>,
        profile: &RepositoryProfile,
        memo: Option<embedded::RustCrates>,
        scope: VerifyScope,
    ) -> VerificationPlan {
        let packet = ImpactPacket {
            changes: path
                .into_iter()
                .map(|path| ChangedFile {
                    path: path.into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        build_plan_scoped_with_rust_crates(
            &packet,
            &Rules::default(),
            &[],
            &VerifyConfig::default(),
            profile,
            scope,
            None,
            &crate::state::layout::Layout::new(root),
            false,
            false,
            memo,
        )
    }

    #[rstest::rstest]
    #[case(None)]
    #[case(Some("README.md"))]
    fn unknown_memo_does_not_refuse_empty_or_cheap_packet(#[case] path: Option<&str>) {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        // A scanner would reject this unlexable Rust input. Unknown cheap-only
        // planning must not scan it or turn the memo into a refusal.
        std::fs::write(tmp.path().join("bad.rs"), [0xff]).unwrap();
        let plan = plan(
            root,
            path,
            &RepositoryProfile::default(),
            Some(embedded::RustCrates::Unknown("unreadable")),
            VerifyScope::Fast,
        );
        assert!(!plan.refused, "{:?}", plan.fallback_reason);
        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    }

    #[test]
    fn not_needed_memo_is_not_recomputed_from_nested_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        std::fs::create_dir(tmp.path().join("nested")).unwrap();
        std::fs::write(tmp.path().join("nested/Cargo.toml"), "not valid toml {{{").unwrap();
        let plan = plan(
            root,
            Some("notes.txt"),
            &RepositoryProfile::default(),
            None,
            VerifyScope::Fast,
        );
        // 0570: an unreferenced non-legacy path is a zero-step plan. The nested
        // manifest is still not walked, so this is not a Rust-detection refusal.
        assert!(!plan.refused, "{:?}", plan.fallback_reason);
        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
        let reason = plan.fallback_reason.as_deref().unwrap_or("");
        assert!(!reason.contains("Rust detection inconclusive"), "{reason}");
    }

    #[test]
    fn unknown_strict_packet_refuses_before_shared_infrastructure_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let plan = plan(
            root,
            Some("Cargo.toml"),
            &RepositoryProfile::default(),
            Some(embedded::RustCrates::Unknown("oversized")),
            VerifyScope::Fast,
        );
        assert!(plan.refused);
        assert!(plan.steps.is_empty());
        assert!(
            plan.fallback_reason
                .as_deref()
                .unwrap()
                .contains("Rust detection inconclusive: oversized")
        );
    }

    #[rstest::rstest]
    #[case(None, false)]
    #[case(Some("README.md"), true)]
    #[case(Some("Cargo.toml"), true)]
    fn malformed_root_guard_is_nonempty_and_precedes_full_fallback(
        #[case] path: Option<&str>,
        #[case] refused: bool,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "not valid toml {{{").unwrap();
        let profile = detect_repository(tmp.path());
        assert!(profile.rust.is_none());
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let plan = plan(root, path, &profile, None, VerifyScope::Fast);
        assert_eq!(plan.refused, refused, "{:?}", plan.fallback_reason);
        if refused {
            assert!(
                plan.fallback_reason
                    .as_deref()
                    .unwrap()
                    .contains("malformed Cargo.toml")
            );
        }
        assert!(plan.steps.is_empty());
    }

    #[test]
    fn unreadable_root_manifest_has_named_class() {
        let tmp = tempfile::tempdir().unwrap();
        // A manifest directory is a portable read failure without ACL or root
        // permission assumptions; profile detection records unreadable evidence.
        std::fs::create_dir(tmp.path().join("Cargo.toml")).unwrap();
        let profile = detect_repository(tmp.path());
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let plan = plan(root, Some("README.md"), &profile, None, VerifyScope::Fast);
        assert!(plan.refused);
        assert!(
            plan.fallback_reason
                .as_deref()
                .unwrap()
                .contains("unreadable Cargo.toml")
        );
    }

    #[test]
    fn full_scope_ignores_unknown_detection_and_root_manifest_guard() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "not valid toml {{{").unwrap();
        let profile = detect_repository(tmp.path());
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let plan = plan(
            root,
            Some("README.md"),
            &profile,
            Some(embedded::RustCrates::Unknown("unreadable")),
            VerifyScope::Full,
        );
        assert!(!plan.refused, "{:?}", plan.fallback_reason);
        assert!(profile.rust.is_none());
        assert!(
            plan.steps
                .iter()
                .all(|step| !step.command.starts_with("cargo "))
        );
        let packet = ImpactPacket {
            changes: vec![ChangedFile {
                path: "README.md".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let baseline = build_plan_with_scope(
            &packet,
            &Rules::default(),
            &[],
            &VerifyConfig::default(),
            &profile,
            VerifyScope::Full,
            root.as_std_path(),
        );
        assert_eq!(
            plan, baseline,
            "Rust discovery must not alter the normal full plan"
        );
    }
}
