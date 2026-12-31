//! 0698, 0705: honest result wording for the Deno, Python, Go and Node fast check.
//!
//! A fast run that a Deno, Python, Go or Node planner owns gets one `FastCheckOutcome`,
//! computed from facts the planner already had: the plan, the working-tree
//! material class and the overlaid change packet. The human lines and the
//! optional `fastCheck` JSON object are derived from it. Nothing here runs a
//! command, reads git, changes an exit code or changes a refusal.
//!
//! 0721: a run that no language owns (Rust, or no planner) gets no outcome and
//! no `fastCheck`, only a reason when it planned no step.

use super::WorkingTreeMaterial;
use crate::commands::verify::{FastCheckJson, FastCheckStepJson};
use crate::impact::packet::ImpactPacket;
use crate::verify::plan::{FastLanguage, VerificationPlan, documents_only, is_document};
use crate::verify::results::VerificationReport;
use crate::verify::runner::VERIFY_STEP_TIMEOUT_EXIT_CODE;
use crate::verify::runner_evidence::TestsRan;
use std::collections::BTreeSet;
use std::path::Path;

const WHITESPACE_COMMANDS: [&str; 2] = ["git diff --check", "git diff --cached --check"];
const DENO_FULL_FORMAT_COMMANDS: [&str; 2] = ["deno fmt --check", "deno task fmt"];
const NAMES_SHOWN: usize = 3;
const NAME_LIMIT: usize = 48;
const PATHS_SHOWN: usize = 5;
const PATH_LIMIT: usize = 60;
const PATH_KEEP: usize = 57;
const JSON_PATHS_LIMIT: usize = 20;

const NO_PACKET_NOTICE: &str =
    "Changed files could not be listed, so this run does not say which of them were checked.";
const NO_EXAMINED_CHANGES_LINE: &str = "No checks ran: the fast check found no uncommitted changes that it examines. Committed changes are not checked.";
const NO_CHANGES_SINCE_BASE_LINE: &str =
    "No checks ran: the fast check found no changes since the base that it examines.";
const IGNORED_PATHS_LINE: &str = "No checks ran: the changed files the fast check found are all in locations it does not examine (the watch ignore list or an exempt directory).";
const GIT_UNAVAILABLE_LINE: &str = "No checks ran: this directory is not a git repository, or git could not open it, so no changed files were examined.";
const NO_STEPS_LINE: &str = "No checks ran: the fast check planned no steps for these changes.";
const SKIPPED_DENO_LINE: &str =
    "Not run: deno format check and deno lint (no changed script file is on disk to run them on).";

/// How much of the changed set the plan covers. This is coverage, not the verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FastKind {
    /// At least one project check ran for the whole changed set.
    Checks,
    /// Project checks ran, but documents or images (or the Deno format and lint
    /// steps) were left without a check.
    PartlyChecked,
    /// Only the two neutral whitespace checks were planned.
    WhitespaceOnly,
    /// No step was planned.
    NoChecks,
}

/// Why no step was planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoChecksReason {
    NoExaminedChanges,
    /// `NoExaminedChanges` on a run that compared with `--base-ref`.
    NoChangesSinceBase,
    GitUnavailable,
    DocumentsOnly,
    IgnoredPathsOnly,
    NoStepsPlanned,
}

impl NoChecksReason {
    /// Reword "no uncommitted changes" for a run that also compared commits.
    pub(super) fn since_base(self) -> Self {
        match self {
            Self::NoExaminedChanges => Self::NoChangesSinceBase,
            other => other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlannedCheck {
    pub(super) command: String,
    pub(super) description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FastCheckOutcome {
    pub(super) language: FastLanguage,
    pub(super) kind: FastKind,
    /// Some only for `FastKind::NoChecks`.
    pub(super) reason: Option<NoChecksReason>,
    /// The plan steps in plan order, as planned.
    pub(super) planned: Vec<PlannedCheck>,
    /// Documents or images the plan accepted without a test or lint step:
    /// sorted, deduplicated, normalized with `/`, not escaped.
    pub(super) unchecked_paths: Vec<String>,
    /// `deno-format` and `deno-lint` when a scoped Deno plan has no script step.
    pub(super) skipped_checks: Vec<&'static str>,
    /// `false` when the plan has steps and the run could not list the current
    /// changes (the live change list failed, so the plan may have been built
    /// from a saved snapshot or without a packet). A run with no steps omits
    /// the key.
    pub(super) changes_listed: bool,
}

impl FastCheckOutcome {
    /// Reword "no uncommitted changes" for a run that also compared commits.
    pub(super) fn since_base(mut self) -> Self {
        self.reason = self.reason.map(NoChecksReason::since_base);
        self
    }
}

/// Facts the plan-building code already holds when the plan is final.
pub(super) struct RunFacts<'a> {
    /// `scope.is_fast()`.
    pub(super) fast_scope: bool,
    /// A manual command was requested.
    pub(super) manual: bool,
    /// A `[[verify.steps]]` plan was configured.
    pub(super) config_plan: bool,
    /// The plan came from the sampled-capture observation.
    pub(super) sampled: bool,
    pub(super) dry_run: bool,
    pub(super) material: WorkingTreeMaterial,
    pub(super) plan: Option<&'a VerificationPlan>,
    pub(super) packet: Option<&'a ImpactPacket>,
}

impl RunFacts<'_> {
    /// The new wording applies to an ordinary fast run of a repository that a
    /// planner owns, and to a sampled-capture plan only when it is a non-refused
    /// dry run. A refused plan never gets an outcome.
    pub(super) fn applies(&self) -> bool {
        self.fast_scope
            && !self.manual
            && !self.config_plan
            && self.plan.is_some_and(|plan| !plan.refused)
            && (!self.sampled || self.dry_run)
    }
}

/// The outcome of a run, or `None` when the wording does not apply. `language`
/// is read only when it applies, so other repositories never detect a profile.
pub(super) fn classify_run(
    facts: &RunFacts<'_>,
    language: impl FnOnce() -> Option<FastLanguage>,
) -> Option<FastCheckOutcome> {
    let plan = facts.plan?;
    if !facts.applies() {
        return None;
    }
    Some(classify(language()?, facts.material, plan, facts.packet))
}

/// 0721: why a run without an outcome planned no step, so that it does not read
/// as passed. `None` when it has steps or the wording does not apply.
pub(super) fn unowned_no_checks(facts: &RunFacts<'_>) -> Option<NoChecksReason> {
    let plan = facts.plan?;
    if !facts.applies() || facts.dry_run || !plan.steps.is_empty() {
        return None;
    }
    Some(no_checks_reason(None, facts.material, facts.packet))
}

/// Classify a non-refused plan. Pure: no git read, no I/O.
pub(super) fn classify(
    language: FastLanguage,
    material: WorkingTreeMaterial,
    plan: &VerificationPlan,
    packet: Option<&ImpactPacket>,
) -> FastCheckOutcome {
    let mut outcome = FastCheckOutcome {
        language,
        kind: FastKind::Checks,
        reason: None,
        planned: plan
            .steps
            .iter()
            .map(|step| PlannedCheck {
                command: step.command.clone(),
                description: step.description.clone(),
            })
            .collect(),
        unchecked_paths: Vec::new(),
        skipped_checks: Vec::new(),
        changes_listed: true,
    };
    if plan.steps.is_empty() {
        let reason = no_checks_reason(Some(language), material, packet);
        outcome.kind = FastKind::NoChecks;
        outcome.reason = Some(reason);
        if reason == NoChecksReason::DocumentsOnly
            && let Some(packet) = packet
        {
            outcome.unchecked_paths = unchecked_documents(language, packet);
        }
        return outcome;
    }
    outcome.changes_listed = packet.is_some();
    if plan.steps.iter().all(|step| {
        WHITESPACE_COMMANDS.contains(&step.command.as_str())
            || crate::verify::assurance::is_whitespace_check_since_commit(&step.command)
    }) {
        outcome.kind = FastKind::WhitespaceOnly;
        return outcome;
    }
    // A Deno full-fallback plan with a whole-project format step (`deno fmt
    // --check`, which also checks Markdown, or a project `fmt` task, whose
    // coverage is not known) makes no "not checked" claim for documents; any
    // other plan lists them.
    let deno_fallback_formats = language == FastLanguage::Deno
        && plan.fallback_reason.is_some()
        && plan
            .steps
            .iter()
            .any(|step| DENO_FULL_FORMAT_COMMANDS.contains(&step.command.as_str()));
    if let Some(packet) = packet
        && !deno_fallback_formats
    {
        outcome.unchecked_paths = unchecked_documents(language, packet);
    }
    if language == FastLanguage::Deno && deno_scripts_skipped(plan) {
        outcome.skipped_checks = vec!["deno-format", "deno-lint"];
    }
    if !outcome.unchecked_paths.is_empty() || !outcome.skipped_checks.is_empty() {
        outcome.kind = FastKind::PartlyChecked;
    }
    outcome
}

/// Without a language there is no documents rule to claim.
fn no_checks_reason(
    language: Option<FastLanguage>,
    material: WorkingTreeMaterial,
    packet: Option<&ImpactPacket>,
) -> NoChecksReason {
    match material {
        WorkingTreeMaterial::Clean => NoChecksReason::NoExaminedChanges,
        WorkingTreeMaterial::Unavailable => NoChecksReason::GitUnavailable,
        WorkingTreeMaterial::Dirty => match packet {
            Some(packet) if packet.changes.is_empty() => NoChecksReason::IgnoredPathsOnly,
            Some(packet) if language.is_some_and(|language| documents_only(language, packet)) => {
                NoChecksReason::DocumentsOnly
            }
            Some(_) | None => NoChecksReason::NoStepsPlanned,
        },
    }
}

/// A scoped Deno plan whose only project step is `deno test --cached-only <files>`
/// (the planner adds format and lint only when a changed script is present). A
/// full-fallback plan carries `fallback_reason` and its own task steps, so it never
/// claims that a changed script was missing.
fn deno_scripts_skipped(plan: &VerificationPlan) -> bool {
    plan.fallback_reason.is_none()
        && plan
            .steps
            .iter()
            .any(|step| step.command.starts_with("deno test --cached-only "))
        && !plan
            .steps
            .iter()
            .any(|step| step.command.starts_with("deno fmt --check"))
}

/// Documents or images among the changes, from both sides of a rename.
fn unchecked_documents(language: FastLanguage, packet: &ImpactPacket) -> Vec<String> {
    let mut found = BTreeSet::new();
    for change in &packet.changes {
        if is_document(language, &change.path) {
            found.insert(display_path(&change.path));
        }
        if let Some(old) = &change.old_path
            && is_document(language, old)
        {
            found.insert(display_path(old));
        }
    }
    found.into_iter().collect()
}

fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    text.trim_start_matches("./").to_string()
}

/// Same rule as the private helpers in `go.rs` and `python.rs`: a control
/// character prints as its `escape_default` form, so a name cannot forge a line.
fn escape_control_chars(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

fn cap_text(text: &str, limit: usize, keep: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(keep).collect();
    format!("{head}...")
}

/// First 48 characters (on a character boundary), then `...` when cut.
fn command_name(command: &str) -> String {
    cap_text(
        &escape_control_chars(command.trim()),
        NAME_LIMIT,
        NAME_LIMIT,
    )
}

/// The first three commands, each cut at 48 characters, joined with `; `.
fn names<'a>(commands: impl IntoIterator<Item = &'a str>) -> String {
    let all: Vec<String> = commands.into_iter().map(command_name).collect();
    let shown = all
        .iter()
        .take(NAMES_SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    if all.len() > NAMES_SHOWN {
        format!("{shown} and {} more", all.len() - NAMES_SHOWN)
    } else {
        shown
    }
}

/// The first five paths, each escaped and cut at 60 characters, joined with `, `.
fn path_list(paths: &[String]) -> String {
    let shown = paths
        .iter()
        .take(PATHS_SHOWN)
        .map(|path| cap_text(&escape_control_chars(path), PATH_LIMIT, PATH_KEEP))
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > PATHS_SHOWN {
        format!("{shown} and {} more", paths.len() - PATHS_SHOWN)
    } else {
        shown
    }
}

/// 0874: the changed files that a run without an outcome did not examine.
pub(super) fn not_examined_line(paths: &[String]) -> Option<String> {
    (!paths.is_empty()).then(|| {
        format!(
            "Not examined: {} (the fast check has no rule for these files).",
            path_list(paths)
        )
    })
}

/// The `notExaminedPaths` of the JSON, cut as `uncheckedPaths` is, and the
/// `notExaminedCount` of all of them.
pub(super) fn not_examined_json(paths: &[String]) -> (Option<usize>, Vec<String>) {
    (
        (!paths.is_empty()).then_some(paths.len()),
        paths.iter().take(JSON_PATHS_LIMIT).cloned().collect(),
    )
}

fn check_count_phrase(count: usize) -> String {
    if count == 1 {
        "1 check".to_string()
    } else {
        format!("{count} checks")
    }
}

/// 0878: true for a command of the automatic plan that runs tests.
fn runs_tests(command: &str) -> bool {
    [
        "cargo test ",
        "cargo nextest run",
        "deno test ",
        "python -m pytest",
        "go test ",
    ]
    .iter()
    .any(|prefix| command.starts_with(prefix))
        || command == "deno task test:ci"
        || ["npm", "pnpm", "yarn", "bun"].iter().any(|manager| {
            command
                .strip_prefix(manager)
                .is_some_and(|rest| matches!(rest, " run test" | " run test:ci"))
        })
}

/// 0878: the result lines of a passing full run of the automatic plan that ran
/// no test; empty for a quick check, a manual command, configured steps and
/// steps from `rules.toml`. Without a fast outcome they take the place of
/// `Verification passed`. A full run that a quick check started (`fast`) keeps
/// its 0698 lines and these follow them; after the whitespace-only line, which
/// already says that no test was planned, only the remedy does. `node` says
/// whether a `test:ci` script would be run; it is read only when lines apply.
pub(super) fn no_tests_lines(
    report: &VerificationReport,
    manual: bool,
    config_plan: bool,
    fast_scope: bool,
    fast: Option<&FastCheckOutcome>,
    node: impl FnOnce() -> bool,
) -> Vec<String> {
    use crate::verify::plan::PlanSource;
    let Some(plan) = report.plan.as_ref() else {
        return Vec::new();
    };
    let full = !fast_scope
        || plan
            .fallback_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("; running full"));
    let automatic = matches!(
        plan.source,
        Some(PlanSource::AutoPolicy | PlanSource::HistoricalRulesFallback)
    ) && !plan.steps.iter().any(|step| {
        step.description.contains("From rules: ") || step.description.contains("Predicted impact (")
    });
    if manual
        || config_plan
        || !full
        || !automatic
        || !report.overall_pass
        || report.results.is_empty()
        || report
            .results
            .iter()
            .any(|result| runs_tests(&result.command))
    {
        return Vec::new();
    }
    let remedy = if node() {
        "For tests, add a `test:ci` script to package.json, or set verify.mode = \"explicit\" and [[verify.steps]] in config."
    } else {
        "For tests, set verify.mode = \"explicit\" and [[verify.steps]] in config."
    };
    // The 0698 lines are printed only when every planned check has a result.
    let said = fast.filter(|outcome| outcome.planned.len() == report.results.len());
    let first = match said.map(|outcome| outcome.kind) {
        Some(FastKind::WhitespaceOnly) => None,
        Some(_) => Some("None of these checks is known to run tests.".to_string()),
        None => Some(format!(
            "Verification passed: {} ran, none of them is known to run tests.",
            check_count_phrase(report.results.len())
        )),
    };
    first.into_iter().chain([remedy.to_string()]).collect()
}

/// `unchecked_paths` is read only for `DocumentsOnly`.
pub(super) fn no_checks_line(reason: Option<NoChecksReason>, unchecked_paths: &[String]) -> String {
    match reason {
        Some(NoChecksReason::NoExaminedChanges) => NO_EXAMINED_CHANGES_LINE.to_string(),
        Some(NoChecksReason::NoChangesSinceBase) => NO_CHANGES_SINCE_BASE_LINE.to_string(),
        Some(NoChecksReason::GitUnavailable) => GIT_UNAVAILABLE_LINE.to_string(),
        Some(NoChecksReason::DocumentsOnly) => format!(
            "No checks ran: the changes the fast check examines are documents or images ({}). It has no check for them.",
            path_list(unchecked_paths)
        ),
        Some(NoChecksReason::IgnoredPathsOnly) => IGNORED_PATHS_LINE.to_string(),
        Some(NoChecksReason::NoStepsPlanned) | None => NO_STEPS_LINE.to_string(),
    }
}

/// The human lines that follow the assurance line on a passing run. Quiet mode
/// prints the aggregate pass line; verbose mode keeps the per-step lines and
/// prints only the informational ones. Empty when the wording must not change:
/// a failed run, or a run whose recorded results differ in number from the plan.
pub(super) fn pass_lines_with(
    outcome: &FastCheckOutcome,
    report: &VerificationReport,
    verbose: bool,
    tests: Option<&TestsRan>,
) -> Vec<String> {
    if !report.overall_pass || report.results.len() != outcome.planned.len() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    match outcome.kind {
        FastKind::NoChecks => {
            return vec![no_checks_line(outcome.reason, &outcome.unchecked_paths)];
        }
        FastKind::WhitespaceOnly => lines.push(format!(
            "Only whitespace checks ran and passed ({}). No {} were planned for this project.",
            names(report.results.iter().map(|result| result.command.as_str())),
            outcome.language.tests_phrase()
        )),
        FastKind::Checks | FastKind::PartlyChecked => {
            if !verbose {
                match tests {
                    Some(tests) => lines.push(format!(
                        "Verification passed: {} ran and succeeded ({}); {}",
                        check_count_phrase(report.results.len()),
                        names(
                            outcome
                                .planned
                                .iter()
                                .map(|check| check.description.as_str())
                        ),
                        tests.clause()
                    )),
                    None => lines.push(format!(
                        "Verification passed: {} ran and succeeded ({}).",
                        check_count_phrase(report.results.len()),
                        names(report.results.iter().map(|result| result.command.as_str()))
                    )),
                }
            }
            if !outcome.unchecked_paths.is_empty() {
                lines.push(format!(
                    "Not checked: {} (documents or images; no test or lint step covers them).",
                    path_list(&outcome.unchecked_paths)
                ));
            }
            if !outcome.skipped_checks.is_empty() {
                lines.push(SKIPPED_DENO_LINE.to_string());
            }
        }
    }
    if !outcome.changes_listed {
        lines.push(NO_PACKET_NOTICE.to_string());
    }
    lines
}

#[cfg(test)]
pub(super) fn pass_lines(
    outcome: &FastCheckOutcome,
    report: &VerificationReport,
    verbose: bool,
) -> Vec<String> {
    pass_lines_with(outcome, report, verbose, None)
}

/// Quiet branch: print the aggregate lines and return true when they replace the
/// old trailing `Verification passed` line.
pub(super) fn print_pass_lines(
    outcome: Option<&FastCheckOutcome>,
    report: &VerificationReport,
    verbose: bool,
    tests: Option<&TestsRan>,
) -> bool {
    let Some(outcome) = outcome else {
        return false;
    };
    let lines = pass_lines_with(outcome, report, verbose, tests);
    for line in &lines {
        println!("{line}");
    }
    !lines.is_empty()
}

/// Planned checks that were never started: the tail of the plan after a
/// report-producing run that stopped early (only a timeout stops the engine).
pub(super) fn not_run<'a>(
    outcome: &'a FastCheckOutcome,
    report: &VerificationReport,
) -> &'a [PlannedCheck] {
    let ran = report.results.len();
    if report.overall_pass || ran >= outcome.planned.len() {
        return &[];
    }
    let in_plan_order = report
        .results
        .iter()
        .zip(&outcome.planned)
        .all(|(result, planned)| result.command == planned.command);
    if in_plan_order {
        &outcome.planned[ran..]
    } else {
        &[]
    }
}

/// The one line that names the checks a stopped run never started.
pub(super) fn not_run_line(
    outcome: &FastCheckOutcome,
    report: &VerificationReport,
) -> Option<String> {
    let missing = not_run(outcome, report);
    if missing.is_empty() {
        return None;
    }
    let timed_out = report
        .results
        .last()
        .is_some_and(|last| last.exit_code == VERIFY_STEP_TIMEOUT_EXIT_CODE);
    let reason = if timed_out {
        "stopped after the timed-out check"
    } else {
        "the run stopped early"
    };
    Some(format!(
        "Not run: {} ({reason}).",
        names(missing.iter().map(|check| check.command.as_str()))
    ))
}

/// Verbose pass: the informational lines. Failure: the `Not run:` line, if any.
pub(super) fn print_after_assurance(
    outcome: Option<&FastCheckOutcome>,
    report: &VerificationReport,
) {
    let Some(outcome) = outcome else {
        return;
    };
    if report.overall_pass {
        print_pass_lines(Some(outcome), report, true, None);
    } else if let Some(line) = not_run_line(outcome, report) {
        println!("{line}");
    }
}

fn coverage_label(kind: FastKind) -> &'static str {
    match kind {
        FastKind::Checks => "checks",
        FastKind::PartlyChecked => "partly-checked",
        FastKind::WhitespaceOnly => "whitespace-only",
        FastKind::NoChecks => "none",
    }
}

pub(super) fn reason_label(reason: NoChecksReason) -> &'static str {
    match reason {
        NoChecksReason::NoExaminedChanges => "no-examined-changes",
        NoChecksReason::NoChangesSinceBase => "no-changes-since-base",
        NoChecksReason::GitUnavailable => "git-unavailable",
        NoChecksReason::DocumentsOnly => "documents-only",
        NoChecksReason::IgnoredPathsOnly => "ignored-paths-only",
        NoChecksReason::NoStepsPlanned => "no-steps-planned",
    }
}

pub(super) fn no_checks_marker(
    outcome: Option<&FastCheckOutcome>,
    dry_run: bool,
) -> Option<&'static str> {
    if dry_run {
        return None;
    }
    let outcome = outcome?;
    if outcome.kind != FastKind::NoChecks {
        return None;
    }
    outcome.reason.map(reason_label)
}

fn base_json(outcome: &FastCheckOutcome, coverage: &str, state: &str) -> FastCheckJson {
    FastCheckJson {
        language: outcome.language.label().to_string(),
        coverage: coverage.to_string(),
        reason: outcome
            .reason
            .map(|reason| reason_label(reason).to_string()),
        state: state.to_string(),
        check_count: 0,
        checks_ran: Vec::new(),
        checks_planned: Vec::new(),
        checks_not_run: Vec::new(),
        unchecked_count: (!outcome.unchecked_paths.is_empty())
            .then_some(outcome.unchecked_paths.len()),
        unchecked_paths: outcome
            .unchecked_paths
            .iter()
            .take(JSON_PATHS_LIMIT)
            .cloned()
            .collect(),
        skipped_checks: outcome
            .skipped_checks
            .iter()
            .map(|check| (*check).to_string())
            .collect(),
        changes_listed: (!outcome.changes_listed).then_some(false),
    }
}

fn planned_step(check: &PlannedCheck) -> FastCheckStepJson {
    FastCheckStepJson {
        command: check.command.clone(),
        description: Some(check.description.clone()),
    }
}

/// `fastCheck` for a dry run: nothing ran, the plan is listed as `checksPlanned`.
pub(super) fn planned_json(outcome: &FastCheckOutcome) -> FastCheckJson {
    let mut json = base_json(outcome, coverage_label(outcome.kind), "planned");
    json.check_count = outcome.planned.len();
    json.checks_planned = outcome.planned.iter().map(planned_step).collect();
    json
}

/// `fastCheck` for an executed run: `checksRan` are the recorded commands;
/// `checksNotRun` and `coverage: incomplete` appear only after a run that stopped.
pub(super) fn executed_json(
    outcome: &FastCheckOutcome,
    report: &VerificationReport,
) -> FastCheckJson {
    let missing = not_run(outcome, report);
    let coverage = if missing.is_empty() {
        coverage_label(outcome.kind)
    } else {
        "incomplete"
    };
    let mut json = base_json(outcome, coverage, "ran");
    json.check_count = report.results.len();
    let by_position = report.results.len() == outcome.planned.len();
    json.checks_ran = report
        .results
        .iter()
        .enumerate()
        .map(|(index, result)| FastCheckStepJson {
            command: result.command.clone(),
            description: (by_position && outcome.planned[index].command == result.command)
                .then(|| outcome.planned[index].description.clone()),
        })
        .collect();
    json.checks_not_run = missing.iter().map(planned_step).collect();
    json
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::verify::test_support::sample_result;
    use crate::impact::packet::ChangedFile;
    use crate::verify::plan::{PlanSource, VerificationStep};
    use std::cell::Cell;
    use std::path::PathBuf;

    const LANGUAGES: [FastLanguage; 4] = [
        FastLanguage::Deno,
        FastLanguage::Python,
        FastLanguage::Go,
        FastLanguage::Node,
    ];

    fn step(command: &str) -> VerificationStep {
        VerificationStep {
            command: command.to_string(),
            timeout_secs: 60,
            description: format!("planned {command}"),
            shell: false,
            budget_source: None,
        }
    }

    fn plan(commands: &[&str]) -> VerificationPlan {
        VerificationPlan {
            source: Some(PlanSource::AutoPolicy),
            steps: commands.iter().map(|command| step(command)).collect(),
            fallback_reason: None,
            refused: false,
        }
    }

    fn fallback_plan(commands: &[&str]) -> VerificationPlan {
        VerificationPlan {
            fallback_reason: Some("fast scope unavailable; running full".to_string()),
            ..plan(commands)
        }
    }

    fn change(path: &str, old_path: Option<&str>) -> ChangedFile {
        ChangedFile {
            path: PathBuf::from(path),
            status: "Modified".to_string(),
            old_path: old_path.map(PathBuf::from),
            ..Default::default()
        }
    }

    fn packet(paths: &[&str]) -> ImpactPacket {
        ImpactPacket {
            changes: paths.iter().map(|path| change(path, None)).collect(),
            ..ImpactPacket::default()
        }
    }

    fn packet_of(changes: Vec<ChangedFile>) -> ImpactPacket {
        ImpactPacket {
            changes,
            ..ImpactPacket::default()
        }
    }

    /// A report whose results follow `plan` step by step with the given exit codes.
    fn report_for(plan: &VerificationPlan, exits: &[i32]) -> VerificationReport {
        let results = plan
            .steps
            .iter()
            .zip(exits)
            .map(|(step, code)| sample_result(&step.command, *code))
            .collect();
        VerificationReport::new(Some(plan.clone()), results)
    }

    fn passing(plan: &VerificationPlan) -> VerificationReport {
        report_for(plan, &vec![0; plan.steps.len()])
    }

    fn dirty(
        language: FastLanguage,
        plan: &VerificationPlan,
        packet: Option<&ImpactPacket>,
    ) -> FastCheckOutcome {
        classify(language, WorkingTreeMaterial::Dirty, plan, packet)
    }

    fn line_of(outcome: &FastCheckOutcome) -> String {
        no_checks_line(outcome.reason, &outcome.unchecked_paths)
    }

    fn facts<'a>(plan: &'a VerificationPlan, packet: Option<&'a ImpactPacket>) -> RunFacts<'a> {
        RunFacts {
            fast_scope: true,
            manual: false,
            config_plan: false,
            sampled: false,
            dry_run: false,
            material: WorkingTreeMaterial::Dirty,
            plan: Some(plan),
            packet,
        }
    }

    #[test]
    fn fast_outcome_extends_the_pass_line_only_when_every_step_has_counts() {
        use crate::verify::runner_evidence::{StepObservation, TestCounts, tests_ran};
        let one = plan(&["vitest a"]);
        let source = packet(&["src/a.js"]);
        let outcome = dirty(FastLanguage::Node, &one, Some(&source));
        let report = passing(&one);
        let tests = tests_ran(
            &[Some(StepObservation {
                counts: TestCounts {
                    passed: 3,
                    failed: 0,
                    pending: 2,
                    todo: 1,
                },
            })],
            1,
        )
        .expect("counted");
        assert_eq!(
            pass_lines_with(&outcome, &report, false, Some(&tests)),
            vec![
                "Verification passed: 1 check ran and succeeded (planned vitest a); 3 tests ran, as the runner reported; a quick check can miss affected tests."
                    .to_string()
            ]
        );
        assert!(pass_lines_with(&outcome, &report, true, Some(&tests)).is_empty());
        assert_eq!(
            pass_lines_with(&outcome, &report, true, Some(&tests)),
            pass_lines_with(&outcome, &report, true, None)
        );
        assert_eq!(
            pass_lines_with(&outcome, &report, false, None),
            vec!["Verification passed: 1 check ran and succeeded (vitest a).".to_string()]
        );
        assert_eq!(
            pass_lines_with(&outcome, &report, false, None),
            pass_lines(&outcome, &report, false)
        );
        let failed = report_for(&one, &[1]);
        assert!(pass_lines_with(&outcome, &failed, false, Some(&tests)).is_empty());
        assert!(pass_lines_with(&outcome, &failed, false, None).is_empty());
    }

    #[test]
    fn a_run_without_a_language_has_a_reason_only_when_it_planned_no_step() {
        let empty = plan(&[]);
        let mut run = facts(&empty, None);
        run.material = WorkingTreeMaterial::Clean;
        assert_eq!(
            unowned_no_checks(&run),
            Some(NoChecksReason::NoExaminedChanges)
        );
        run.material = WorkingTreeMaterial::Unavailable;
        assert_eq!(
            unowned_no_checks(&run),
            Some(NoChecksReason::GitUnavailable)
        );
        let ignored = packet(&[]);
        assert_eq!(
            unowned_no_checks(&facts(&empty, Some(&ignored))),
            Some(NoChecksReason::IgnoredPathsOnly)
        );
        let documents = packet(&["README.md"]);
        assert_eq!(
            unowned_no_checks(&facts(&empty, Some(&documents))),
            Some(NoChecksReason::NoStepsPlanned)
        );

        run.dry_run = true;
        assert_eq!(unowned_no_checks(&run), None);
        let with_step = plan(&["cargo fmt --all -- --check"]);
        assert_eq!(unowned_no_checks(&facts(&with_step, None)), None);
    }

    #[test]
    fn u01_zero_step_clean_tree_is_no_examined_changes_for_every_language() {
        let saved = packet(&["README.md"]);
        for language in LANGUAGES {
            for packet in [None, Some(&saved)] {
                let outcome = classify(language, WorkingTreeMaterial::Clean, &plan(&[]), packet);
                assert_eq!(outcome.kind, FastKind::NoChecks, "{language:?}");
                assert_eq!(
                    outcome.reason,
                    Some(NoChecksReason::NoExaminedChanges),
                    "{language:?}"
                );
                assert!(outcome.planned.is_empty());
                assert!(outcome.unchecked_paths.is_empty());
                assert!(outcome.changes_listed);
                assert_eq!(line_of(&outcome), NO_EXAMINED_CHANGES_LINE);
            }
        }
    }

    #[test]
    fn u02_unavailable_material_is_git_unavailable() {
        for language in LANGUAGES {
            let outcome = classify(language, WorkingTreeMaterial::Unavailable, &plan(&[]), None);
            assert_eq!(outcome.kind, FastKind::NoChecks);
            assert_eq!(outcome.reason, Some(NoChecksReason::GitUnavailable));
            assert_eq!(line_of(&outcome), GIT_UNAVAILABLE_LINE);
        }
    }

    #[test]
    fn u03_documents_only_lists_sorted_deduped_paths_and_a_source_rename_is_not_documents_only() {
        let docs = packet(&["docs/b.md", "README.md", "docs/b.md"]);
        let outcome = dirty(FastLanguage::Python, &plan(&[]), Some(&docs));
        assert_eq!(outcome.reason, Some(NoChecksReason::DocumentsOnly));
        assert_eq!(outcome.unchecked_paths, vec!["README.md", "docs/b.md"]);
        assert_eq!(
            line_of(&outcome),
            "No checks ran: the changes the fast check examines are documents or images (README.md, docs/b.md). It has no check for them."
        );
        let rename = packet_of(vec![change("docs/guide.md", Some("src/app.py"))]);
        let outcome = dirty(FastLanguage::Python, &plan(&[]), Some(&rename));
        assert_eq!(outcome.reason, Some(NoChecksReason::NoStepsPlanned));
        assert!(outcome.unchecked_paths.is_empty());
    }

    #[test]
    fn u04_dirty_tree_with_an_empty_packet_is_ignored_paths_only() {
        let empty = ImpactPacket::default();
        for language in LANGUAGES {
            let outcome = dirty(language, &plan(&[]), Some(&empty));
            assert_eq!(outcome.kind, FastKind::NoChecks);
            assert_eq!(outcome.reason, Some(NoChecksReason::IgnoredPathsOnly));
            assert_eq!(line_of(&outcome), IGNORED_PATHS_LINE);
        }
    }

    #[test]
    fn u05_dirty_tree_with_non_document_changes_and_no_steps_is_no_steps_planned() {
        let source = packet(&["src/app.py"]);
        let outcome = dirty(FastLanguage::Python, &plan(&[]), Some(&source));
        assert_eq!(outcome.reason, Some(NoChecksReason::NoStepsPlanned));
        assert_eq!(line_of(&outcome), NO_STEPS_LINE);
    }

    #[test]
    fn u06_one_pytest_step_without_documents_is_checks() {
        let plan = plan(&["python -m pytest tests/test_a.py"]);
        let changed = packet(&["src/a.py", "tests/test_a.py"]);
        let outcome = dirty(FastLanguage::Python, &plan, Some(&changed));
        assert_eq!(outcome.kind, FastKind::Checks);
        assert_eq!(outcome.reason, None);
        assert!(outcome.unchecked_paths.is_empty());
        assert!(outcome.skipped_checks.is_empty());
        assert!(outcome.changes_listed);
        assert_eq!(outcome.planned.len(), 1);
        assert_eq!(
            outcome.planned[0].command,
            "python -m pytest tests/test_a.py"
        );
    }

    #[test]
    fn u07_source_plus_readme_on_a_scoped_plan_is_partly_checked() {
        let plan = plan(&["go test ./a"]);
        let changed = packet(&["a/a.go", "README.md"]);
        let outcome = dirty(FastLanguage::Go, &plan, Some(&changed));
        assert_eq!(outcome.kind, FastKind::PartlyChecked);
        assert_eq!(outcome.unchecked_paths, vec!["README.md"]);
    }

    #[test]
    fn u08_deno_test_only_plan_is_partly_checked_and_a_full_plan_makes_no_such_claim() {
        let test_only = plan(&["deno test --cached-only src/a_test.ts"]);
        let deleted = packet(&["src/a.ts"]);
        let outcome = dirty(FastLanguage::Deno, &test_only, Some(&deleted));
        assert_eq!(outcome.kind, FastKind::PartlyChecked);
        assert_eq!(outcome.skipped_checks, vec!["deno-format", "deno-lint"]);
        assert!(outcome.unchecked_paths.is_empty());

        let complete = plan(&[
            "deno fmt --check src/a.ts",
            "deno lint src/a.ts",
            "deno test --cached-only src/a_test.ts",
        ]);
        let changed = packet(&["src/a.ts"]);
        let outcome = dirty(FastLanguage::Deno, &complete, Some(&changed));
        assert_eq!(outcome.kind, FastKind::Checks);
        assert!(outcome.skipped_checks.is_empty());

        let full_tasks = fallback_plan(&["deno test --cached-only", "deno task build"]);
        let outcome = dirty(FastLanguage::Deno, &full_tasks, Some(&changed));
        assert!(
            outcome.skipped_checks.is_empty(),
            "a full plan has no script rule"
        );
        let fallback_with_args = fallback_plan(&["deno test --cached-only src/a_test.ts"]);
        let outcome = dirty(FastLanguage::Deno, &fallback_with_args, Some(&changed));
        assert!(
            outcome.skipped_checks.is_empty(),
            "a fallback plan has no script rule"
        );
        let python = dirty(FastLanguage::Python, &test_only, Some(&deleted));
        assert!(python.skipped_checks.is_empty(), "only Deno has the rule");
    }

    #[test]
    fn u09_two_neutral_steps_with_a_fallback_reason_are_whitespace_only() {
        let plan = fallback_plan(&["git diff --cached --check", "git diff --check"]);
        let changed = packet(&["src/a.py", "README.md"]);
        let outcome = dirty(FastLanguage::Python, &plan, Some(&changed));
        assert_eq!(outcome.kind, FastKind::WhitespaceOnly);
        assert!(
            outcome.unchecked_paths.is_empty(),
            "whitespace lists no documents"
        );
        assert!(outcome.skipped_checks.is_empty());
        let only_one = fallback_plan(&["git diff --check"]);
        let outcome = dirty(FastLanguage::Go, &only_one, Some(&changed));
        assert_eq!(outcome.kind, FastKind::WhitespaceOnly);
    }

    #[test]
    fn u10_fallback_plan_with_a_project_step_and_a_readme_is_partly_checked() {
        let plan = fallback_plan(&[
            "git diff --cached --check",
            "git diff --check",
            "python -m pytest",
        ]);
        let changed = packet(&["src/a.py", "README.md"]);
        let outcome = dirty(FastLanguage::Python, &plan, Some(&changed));
        assert_eq!(outcome.kind, FastKind::PartlyChecked);
        assert_eq!(outcome.unchecked_paths, vec!["README.md"]);
    }

    #[test]
    fn u10b_deno_full_fallback_makes_no_unchecked_document_claim() {
        let plan = fallback_plan(&[
            "git diff --cached --check",
            "git diff --check",
            "deno fmt --check",
            "deno lint",
            "deno test --cached-only",
        ]);
        let changed = packet(&["src/a.ts", "README.md"]);
        let outcome = dirty(FastLanguage::Deno, &plan, Some(&changed));
        assert_eq!(outcome.kind, FastKind::Checks);
        assert!(outcome.unchecked_paths.is_empty());
        assert!(outcome.skipped_checks.is_empty());
    }

    #[test]
    fn u10c_deno_full_fallback_with_a_format_task_makes_no_unchecked_document_claim() {
        let plan = fallback_plan(&[
            "git diff --cached --check",
            "git diff --check",
            "deno task fmt",
            "deno task test:ci",
        ]);
        let changed = packet(&["src/a.ts", "README.md"]);
        let outcome = dirty(FastLanguage::Deno, &plan, Some(&changed));
        assert_eq!(outcome.kind, FastKind::Checks);
        assert!(outcome.unchecked_paths.is_empty());
        assert!(outcome.skipped_checks.is_empty());
    }

    #[test]
    fn u10d_deno_full_fallback_without_a_format_step_lists_the_document() {
        let plan = fallback_plan(&[
            "git diff --cached --check",
            "git diff --check",
            "deno task test:ci",
        ]);
        let changed = packet(&["src/a.ts", "README.md"]);
        let outcome = dirty(FastLanguage::Deno, &plan, Some(&changed));
        assert_eq!(outcome.kind, FastKind::PartlyChecked);
        assert_eq!(outcome.unchecked_paths, vec!["README.md"]);
    }

    #[test]
    fn u12_name_rule_cuts_at_48_characters_on_a_char_boundary() {
        let long = "a".repeat(60);
        let cut = command_name(&long);
        assert_eq!(cut, format!("{}...", "a".repeat(48)));
        let exact = "b".repeat(48);
        assert_eq!(command_name(&exact), exact);
        let wide = "\u{e9}".repeat(60);
        assert_eq!(command_name(&wide), format!("{}...", "\u{e9}".repeat(48)));
        assert_eq!(command_name("  go test ./a  "), "go test ./a");
        assert_eq!(command_name(&long), command_name(&long));
    }

    #[test]
    fn u13_name_rule_appends_and_n_more_after_three_names() {
        assert_eq!(names(["c1", "c2", "c3"]), "c1; c2; c3");
        assert_eq!(
            names(["c1", "c2", "c3", "c4", "c5"]),
            "c1; c2; c3 and 2 more"
        );
        assert_eq!(names(["c1"]), "c1");
    }

    #[test]
    fn u14_check_count_phrase_is_singular_for_one() {
        assert_eq!(check_count_phrase(1), "1 check");
        assert_eq!(check_count_phrase(2), "2 checks");
        assert_eq!(check_count_phrase(7), "7 checks");
    }

    #[test]
    fn u15_no_overclaim_for_every_kind_and_reason() {
        let one = plan(&["python -m pytest tests/test_a.py"]);
        let two_neutral = fallback_plan(&["git diff --cached --check", "git diff --check"]);
        let docs = packet(&["README.md"]);
        let source = packet(&["src/a.py"]);
        let source_and_docs = packet(&["src/a.py", "README.md"]);
        let empty = ImpactPacket::default();
        let zero = plan(&[]);
        let cases: Vec<(FastCheckOutcome, VerificationReport)> = vec![
            (
                dirty(FastLanguage::Python, &one, Some(&source)),
                passing(&one),
            ),
            (
                dirty(FastLanguage::Python, &one, Some(&source_and_docs)),
                passing(&one),
            ),
            (
                dirty(FastLanguage::Python, &two_neutral, Some(&source)),
                passing(&two_neutral),
            ),
            (
                classify(FastLanguage::Go, WorkingTreeMaterial::Clean, &zero, None),
                passing(&zero),
            ),
            (
                classify(
                    FastLanguage::Go,
                    WorkingTreeMaterial::Unavailable,
                    &zero,
                    None,
                ),
                passing(&zero),
            ),
            (dirty(FastLanguage::Go, &zero, Some(&docs)), passing(&zero)),
            (dirty(FastLanguage::Go, &zero, Some(&empty)), passing(&zero)),
            (
                dirty(FastLanguage::Go, &zero, Some(&source)),
                passing(&zero),
            ),
            (dirty(FastLanguage::Deno, &zero, None), passing(&zero)),
        ];
        for (outcome, report) in &cases {
            for verbose in [false, true] {
                let lines = pass_lines(outcome, report, verbose);
                for line in &lines {
                    assert!(!line.contains("all tests"), "{line}");
                    assert!(!line.contains("tests pass"), "{line}");
                    assert!(!line.ends_with(' '), "{line}");
                    match outcome.kind {
                        FastKind::NoChecks => {
                            assert!(line.starts_with("No checks ran:"), "{line}");
                            assert!(!line.contains("passed"), "{line}");
                            assert!(!line.contains("Verification"), "{line}");
                        }
                        FastKind::WhitespaceOnly => {
                            assert!(!line.starts_with("Verification passed"), "{line}");
                        }
                        FastKind::Checks | FastKind::PartlyChecked => {
                            assert!(
                                line.starts_with("Verification passed: ")
                                    || line.starts_with("Not checked:")
                                    || line.starts_with("Not run:"),
                                "{line}"
                            );
                            assert_ne!(line, "Verification passed");
                        }
                    }
                }
                if !verbose && matches!(outcome.kind, FastKind::Checks | FastKind::PartlyChecked) {
                    assert!(lines[0].starts_with("Verification passed: "), "{lines:?}");
                }
            }
        }
    }

    #[test]
    fn u16_pass_lines_quiet_and_verbose_differ_as_the_table_says() {
        let checks = plan(&["python -m pytest tests/test_a.py", "git diff --check"]);
        let source = packet(&["src/a.py"]);
        let outcome = dirty(FastLanguage::Python, &checks, Some(&source));
        let report = passing(&checks);
        assert_eq!(
            pass_lines(&outcome, &report, false),
            vec![
                "Verification passed: 2 checks ran and succeeded (python -m pytest tests/test_a.py; git diff --check)."
                    .to_string()
            ]
        );
        assert!(pass_lines(&outcome, &report, true).is_empty());

        let with_docs = packet(&["src/a.py", "README.md"]);
        let outcome = dirty(FastLanguage::Python, &checks, Some(&with_docs));
        let not_checked =
            "Not checked: README.md (documents or images; no test or lint step covers them)."
                .to_string();
        let quiet = pass_lines(&outcome, &report, false);
        assert_eq!(quiet.len(), 2);
        assert!(quiet[0].starts_with("Verification passed: 2 checks ran"));
        assert_eq!(quiet[1], not_checked);
        assert_eq!(pass_lines(&outcome, &report, true), vec![not_checked]);

        let deno = plan(&["deno test --cached-only src/a_test.ts"]);
        let deleted = packet(&["src/a.ts"]);
        let outcome = dirty(FastLanguage::Deno, &deno, Some(&deleted));
        let report = passing(&deno);
        let quiet = pass_lines(&outcome, &report, false);
        assert_eq!(
            quiet,
            vec![
                "Verification passed: 1 check ran and succeeded (deno test --cached-only src/a_test.ts).".to_string(),
                SKIPPED_DENO_LINE.to_string(),
            ]
        );
        assert_eq!(
            pass_lines(&outcome, &report, true),
            vec![SKIPPED_DENO_LINE.to_string()]
        );

        let neutral = fallback_plan(&["git diff --cached --check", "git diff --check"]);
        let outcome = dirty(FastLanguage::Python, &neutral, Some(&source));
        let report = passing(&neutral);
        let whitespace = "Only whitespace checks ran and passed (git diff --cached --check; git diff --check). No Python tests were planned for this project.".to_string();
        assert_eq!(
            pass_lines(&outcome, &report, false),
            vec![whitespace.clone()]
        );
        assert_eq!(pass_lines(&outcome, &report, true), vec![whitespace]);
        let outcome = dirty(FastLanguage::Go, &neutral, Some(&source));
        assert!(
            pass_lines(&outcome, &report, false)[0]
                .ends_with("No Go tests were planned for this project.")
        );
        let outcome = dirty(FastLanguage::Deno, &neutral, Some(&source));
        assert!(
            pass_lines(&outcome, &report, false)[0]
                .ends_with("No Deno tasks were planned for this project.")
        );

        let zero = plan(&[]);
        let outcome = classify(
            FastLanguage::Python,
            WorkingTreeMaterial::Clean,
            &zero,
            None,
        );
        let report = passing(&zero);
        assert_eq!(
            pass_lines(&outcome, &report, false),
            vec![NO_EXAMINED_CHANGES_LINE.to_string()]
        );
        assert_eq!(
            pass_lines(&outcome, &report, true),
            vec![NO_EXAMINED_CHANGES_LINE.to_string()]
        );

        let failed = report_for(&checks, &[1, 0]);
        let outcome = dirty(FastLanguage::Python, &checks, Some(&source));
        assert!(pass_lines(&outcome, &failed, false).is_empty());
        let short = VerificationReport::new(
            Some(checks.clone()),
            vec![sample_result("python -m pytest tests/test_a.py", 0)],
        );
        assert!(
            pass_lines(&outcome, &short, false).is_empty(),
            "a result count that differs from the plan keeps the old line"
        );
    }

    #[test]
    fn u17_fast_check_json_shape_omits_empty_lists_and_caps_unchecked_paths() {
        let one = plan(&["python -m pytest tests/test_a.py"]);
        let mut paths: Vec<String> = (0..25)
            .map(|index| format!("docs/d{index:02}.md"))
            .collect();
        paths.push("src/a.py".to_string());
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let changed = packet(&refs);
        let outcome = dirty(FastLanguage::Python, &one, Some(&changed));
        let value = serde_json::to_value(planned_json(&outcome)).unwrap();
        assert_eq!(value["language"], "python");
        assert_eq!(value["coverage"], "partly-checked");
        assert_eq!(value["state"], "planned");
        assert_eq!(value["checkCount"], 1);
        assert_eq!(
            value["checksPlanned"][0]["command"],
            "python -m pytest tests/test_a.py"
        );
        assert_eq!(value["uncheckedCount"], 25);
        assert_eq!(value["uncheckedPaths"].as_array().unwrap().len(), 20);
        assert_eq!(value["uncheckedPaths"][0], "docs/d00.md");
        assert_eq!(value["uncheckedPaths"][19], "docs/d19.md");
        for absent in [
            "checksRan",
            "checksNotRun",
            "reason",
            "skippedChecks",
            "changesListed",
        ] {
            assert!(
                value.get(absent).is_none(),
                "{absent} must be omitted: {value}"
            );
        }
        assert!(value.get("kind").is_none(), "the key kind is reserved");

        let zero = classify(
            FastLanguage::Go,
            WorkingTreeMaterial::Clean,
            &plan(&[]),
            None,
        );
        let value = serde_json::to_value(planned_json(&zero)).unwrap();
        assert_eq!(value["coverage"], "none");
        assert_eq!(value["reason"], "no-examined-changes");
        assert_eq!(value["checkCount"], 0);
        for absent in [
            "checksPlanned",
            "checksRan",
            "uncheckedCount",
            "uncheckedPaths",
        ] {
            assert!(
                value.get(absent).is_none(),
                "{absent} must be omitted: {value}"
            );
        }
    }

    #[test]
    fn u20_applicability_predicate_matrix() {
        let planned = plan(&["go test ./a"]);
        let changed = packet(&["a/a.go"]);
        let go = || Some(FastLanguage::Go);
        assert!(classify_run(&facts(&planned, Some(&changed)), go).is_some());

        let mut not_fast = facts(&planned, Some(&changed));
        not_fast.fast_scope = false;
        assert!(!not_fast.applies());
        assert!(classify_run(&not_fast, go).is_none());

        let mut manual = facts(&planned, Some(&changed));
        manual.manual = true;
        assert!(classify_run(&manual, go).is_none());

        let mut configured = facts(&planned, Some(&changed));
        configured.config_plan = true;
        assert!(classify_run(&configured, go).is_none());

        let mut live_sampled = facts(&planned, Some(&changed));
        live_sampled.sampled = true;
        assert!(
            !live_sampled.applies(),
            "a live sampled plan is a refusal path"
        );
        assert!(classify_run(&live_sampled, go).is_none());

        let mut sampled_dry_run = facts(&planned, Some(&changed));
        sampled_dry_run.sampled = true;
        sampled_dry_run.dry_run = true;
        assert!(sampled_dry_run.applies());
        assert!(classify_run(&sampled_dry_run, go).is_some());

        let refused = VerificationPlan {
            refused: true,
            ..plan(&[])
        };
        let mut refused_sampled = facts(&refused, None);
        refused_sampled.sampled = true;
        refused_sampled.dry_run = true;
        assert!(classify_run(&refused_sampled, go).is_none());
        assert!(classify_run(&facts(&refused, None), go).is_none());

        let mut no_plan = facts(&planned, Some(&changed));
        no_plan.plan = None;
        assert!(classify_run(&no_plan, go).is_none());

        let calls = Cell::new(0);
        let counted = || {
            calls.set(calls.get() + 1);
            Some(FastLanguage::Go)
        };
        assert!(classify_run(&manual, counted).is_none());
        assert_eq!(
            calls.get(),
            0,
            "no language lookup when the wording does not apply"
        );
        assert!(classify_run(&facts(&planned, Some(&changed)), counted).is_some());
        assert_eq!(calls.get(), 1);
        assert!(classify_run(&facts(&planned, Some(&changed)), || None).is_none());
    }

    #[test]
    fn u21_rename_rule_lists_document_sides_only() {
        let one = plan(&["python -m pytest tests/test_a.py"]);
        let listed = |old: &str, new: &str| {
            let changed = packet_of(vec![change(new, Some(old))]);
            dirty(FastLanguage::Python, &one, Some(&changed)).unchecked_paths
        };
        assert_eq!(listed("docs/old.md", "src/a.py"), vec!["docs/old.md"]);
        assert_eq!(listed("src/a.py", "docs/new.md"), vec!["docs/new.md"]);
        assert_eq!(
            listed("docs/old.md", "docs/new.md"),
            vec!["docs/new.md", "docs/old.md"]
        );
        assert!(listed("src/a.py", "src/b.py").is_empty());

        let zero = plan(&[]);
        let reason = |old: &str, new: &str| {
            let changed = packet_of(vec![change(new, Some(old))]);
            dirty(FastLanguage::Python, &zero, Some(&changed)).reason
        };
        assert_eq!(
            reason("src/a.py", "docs/new.md"),
            Some(NoChecksReason::NoStepsPlanned)
        );
        assert_eq!(
            reason("docs/old.md", "src/a.py"),
            Some(NoChecksReason::NoStepsPlanned)
        );
        assert_eq!(
            reason("docs/old.md", "docs/new.md"),
            Some(NoChecksReason::DocumentsOnly)
        );
    }

    #[test]
    fn u22_control_characters_are_escaped_on_human_lines_and_raw_in_json() {
        assert_eq!(escape_control_chars("a\nb"), "a\\nb");
        assert_eq!(escape_control_chars("a\tb"), "a\\tb");
        assert_eq!(escape_control_chars("a\u{1b}[31mb"), "a\\u{1b}[31mb");
        assert_eq!(escape_control_chars("plain/path.md"), "plain/path.md");
        assert_eq!(escape_control_chars("caf\u{e9}"), "caf\u{e9}");

        let raw = "docs/a\nb\u{1b}[31m\tx.md".to_string();
        let one = plan(&["python -m pytest tests/test_a.py"]);
        let mut outcome = dirty(FastLanguage::Python, &one, Some(&packet(&["src/a.py"])));
        outcome.unchecked_paths = vec![raw.clone()];
        outcome.kind = FastKind::PartlyChecked;
        let lines = pass_lines(&outcome, &passing(&one), false);
        assert_eq!(
            lines[1],
            "Not checked: docs/a\\nb\\u{1b}[31m\\tx.md (documents or images; no test or lint step covers them)."
        );
        assert!(
            lines
                .iter()
                .all(|line| !line.contains('\n') && !line.contains('\u{1b}'))
        );
        assert_eq!(planned_json(&outcome).unchecked_paths, vec![raw]);

        let report = VerificationReport::new(
            Some(one.clone()),
            vec![sample_result("python -m pytest a\nb.py", 0)],
        );
        let lines = pass_lines(&outcome, &report, false);
        assert_eq!(
            lines[0],
            "Verification passed: 1 check ran and succeeded (python -m pytest a\\nb.py)."
        );

        let long = "d".repeat(200);
        let wide = "\u{e9}".repeat(100);
        assert_eq!(path_list(&[long]), format!("{}...", "d".repeat(57)));
        assert_eq!(path_list(&[wide]), format!("{}...", "\u{e9}".repeat(57)));
        let exact = "e".repeat(60);
        assert_eq!(path_list(std::slice::from_ref(&exact)), exact);
        let seven: Vec<String> = (1..=7).map(|index| format!("p{index}")).collect();
        assert_eq!(path_list(&seven), "p1, p2, p3, p4, p5 and 2 more");
    }

    #[test]
    fn u23_executed_json_says_ran_and_planned_json_says_planned() {
        let two = plan(&["python -m pytest tests/test_a.py", "git diff --check"]);
        let changed = packet(&["src/a.py"]);
        let outcome = dirty(FastLanguage::Python, &two, Some(&changed));
        let executed = executed_json(&outcome, &passing(&two));
        assert_eq!(executed.state, "ran");
        assert_eq!(executed.check_count, 2);
        assert_eq!(executed.checks_ran.len(), 2);
        assert_eq!(
            executed.checks_ran[0].command,
            "python -m pytest tests/test_a.py"
        );
        assert_eq!(
            executed.checks_ran[0].description.as_deref(),
            Some("planned python -m pytest tests/test_a.py")
        );
        assert!(executed.checks_planned.is_empty());
        assert!(executed.checks_not_run.is_empty());
        let value = serde_json::to_value(&executed).unwrap();
        assert!(value.get("checksPlanned").is_none());
        assert_eq!(value["coverage"], "checks");

        let planned = planned_json(&outcome);
        assert_eq!(planned.state, "planned");
        assert_eq!(planned.check_count, 2);
        assert_eq!(planned.checks_planned.len(), 2);
        assert!(planned.checks_ran.is_empty());
        let value = serde_json::to_value(&planned).unwrap();
        assert!(value.get("checksRan").is_none());

        let short = VerificationReport::new(
            Some(two.clone()),
            vec![sample_result("python -m pytest tests/test_a.py", 0)],
        );
        let executed = executed_json(&outcome, &short);
        assert_eq!(
            executed.checks_ran[0].description, None,
            "no description unless counts match"
        );
    }

    #[test]
    fn u25_sampled_dry_run_matches_the_ordinary_arm_and_a_refused_or_live_sample_gives_none() {
        let planned = plan(&["python -m pytest tests/test_a.py"]);
        let changed = packet(&["src/a.py", "README.md"]);
        let python = || Some(FastLanguage::Python);
        let ordinary = classify_run(&facts(&planned, Some(&changed)), python);
        let mut sampled = facts(&planned, Some(&changed));
        sampled.sampled = true;
        sampled.dry_run = true;
        let from_sample = classify_run(&sampled, python);
        assert!(ordinary.is_some());
        assert_eq!(from_sample, ordinary);

        let refused = VerificationPlan {
            refused: true,
            fallback_reason: Some("refused".to_string()),
            ..plan(&[])
        };
        let mut refused_sample = facts(&refused, None);
        refused_sample.sampled = true;
        refused_sample.dry_run = true;
        assert!(classify_run(&refused_sample, python).is_none());
        sampled.dry_run = false;
        assert!(classify_run(&sampled, python).is_none());
    }

    #[test]
    fn u26_no_packet_checks_list_no_documents_and_zero_steps_without_a_packet_is_no_steps_planned()
    {
        let one = plan(&["python -m pytest"]);
        let outcome = dirty(FastLanguage::Python, &one, None);
        assert_eq!(outcome.kind, FastKind::Checks);
        assert!(outcome.unchecked_paths.is_empty());
        assert!(!outcome.changes_listed);
        let lines = pass_lines(&outcome, &passing(&one), false);
        assert!(
            lines.iter().all(|line| !line.starts_with("Not checked:")),
            "{lines:?}"
        );

        let zero = plan(&[]);
        let outcome = dirty(FastLanguage::Python, &zero, None);
        assert_eq!(outcome.reason, Some(NoChecksReason::NoStepsPlanned));
        assert_ne!(outcome.reason, Some(NoChecksReason::IgnoredPathsOnly));
        assert!(
            outcome.changes_listed,
            "a zero-step outcome never claims a missing list"
        );
    }

    #[test]
    fn u27_not_run_returns_the_plan_tail_only_after_a_timeout() {
        let three = plan(&[
            "deno fmt --check src/a.ts",
            "deno lint src/a.ts",
            "deno test --cached-only src/a_test.ts",
        ]);
        let changed = packet(&["src/a.ts"]);
        let outcome = dirty(FastLanguage::Deno, &three, Some(&changed));

        let timed_out = report_for(&three, &[VERIFY_STEP_TIMEOUT_EXIT_CODE]);
        let missing = not_run(&outcome, &timed_out);
        assert_eq!(missing.len(), 2);
        assert_eq!(missing[0].command, "deno lint src/a.ts");
        assert_eq!(missing[1].command, "deno test --cached-only src/a_test.ts");

        let ordinary_failure = report_for(&three, &[1, 0, 0]);
        assert!(!ordinary_failure.overall_pass);
        assert!(not_run(&outcome, &ordinary_failure).is_empty());
        assert!(not_run(&outcome, &passing(&three)).is_empty());

        let reordered = VerificationReport::new(
            Some(three.clone()),
            vec![sample_result(
                "deno lint src/a.ts",
                VERIFY_STEP_TIMEOUT_EXIT_CODE,
            )],
        );
        assert!(
            not_run(&outcome, &reordered).is_empty(),
            "a different order claims nothing"
        );
    }

    #[test]
    fn u28_not_run_line_literal_reason_escape_cap_and_no_pass_words() {
        let three = plan(&[
            "deno fmt --check src/a.ts",
            "deno lint src/a.ts",
            "deno test --cached-only src/a_test.ts",
        ]);
        let changed = packet(&["src/a.ts"]);
        let outcome = dirty(FastLanguage::Deno, &three, Some(&changed));
        let timed_out = report_for(&three, &[VERIFY_STEP_TIMEOUT_EXIT_CODE]);
        assert_eq!(
            not_run_line(&outcome, &timed_out).as_deref(),
            Some(
                "Not run: deno lint src/a.ts; deno test --cached-only src/a_test.ts (stopped after the timed-out check)."
            )
        );
        let early = report_for(&three, &[1]);
        assert_eq!(
            not_run_line(&outcome, &early).as_deref(),
            Some(
                "Not run: deno lint src/a.ts; deno test --cached-only src/a_test.ts (the run stopped early)."
            )
        );

        let odd = plan(&["deno fmt --check a.ts", "deno lint a\nb.ts"]);
        let outcome = dirty(FastLanguage::Deno, &odd, Some(&changed));
        let line = not_run_line(
            &outcome,
            &report_for(&odd, &[VERIFY_STEP_TIMEOUT_EXIT_CODE]),
        )
        .unwrap();
        assert_eq!(
            line,
            "Not run: deno lint a\\nb.ts (stopped after the timed-out check)."
        );

        let many = plan(&["c1", "c2", "c3", "c4", "c5", "c6"]);
        let outcome = dirty(FastLanguage::Go, &many, Some(&changed));
        let line = not_run_line(
            &outcome,
            &report_for(&many, &[VERIFY_STEP_TIMEOUT_EXIT_CODE]),
        )
        .unwrap();
        assert_eq!(
            line,
            "Not run: c2; c3; c4 and 2 more (stopped after the timed-out check)."
        );
        for text in [
            &line,
            &not_run_line(&outcome, &report_for(&many, &[1])).unwrap(),
        ] {
            assert!(text.starts_with("Not run: "), "{text}");
            assert!(!text.contains("passed"), "{text}");
            assert!(!text.contains("Verification"), "{text}");
        }
    }

    #[test]
    fn u29_incomplete_coverage_outranks_partly_checked_and_an_ordinary_failure_keeps_its_coverage()
    {
        let three = plan(&[
            "deno fmt --check src/a.ts",
            "deno lint src/a.ts",
            "deno test --cached-only src/a_test.ts",
        ]);
        let changed = packet(&["src/a.ts", "README.md"]);
        let outcome = dirty(FastLanguage::Deno, &three, Some(&changed));
        assert_eq!(outcome.kind, FastKind::PartlyChecked);

        let timed_out = report_for(&three, &[VERIFY_STEP_TIMEOUT_EXIT_CODE]);
        let json = executed_json(&outcome, &timed_out);
        assert_eq!(json.coverage, "incomplete");
        assert_eq!(json.check_count, 1);
        assert_eq!(json.checks_ran.len(), 1);
        assert_eq!(json.checks_not_run.len(), 2);
        assert_eq!(json.checks_not_run[0].command, "deno lint src/a.ts");
        assert_eq!(
            json.checks_not_run[0].description.as_deref(),
            Some("planned deno lint src/a.ts")
        );
        let value = serde_json::to_value(&json).unwrap();
        assert_eq!(value["checksNotRun"].as_array().unwrap().len(), 2);

        let ordinary = report_for(&three, &[1, 0, 0]);
        let json = executed_json(&outcome, &ordinary);
        assert_eq!(json.coverage, "partly-checked");
        assert!(json.checks_not_run.is_empty());
        let value = serde_json::to_value(&json).unwrap();
        assert!(value.get("checksNotRun").is_none());

        let passed = executed_json(&outcome, &passing(&three));
        assert_eq!(passed.coverage, "partly-checked");
    }

    #[test]
    fn u30_not_run_line_is_none_on_success_and_on_an_ordinary_failure() {
        let two = plan(&["go test ./a", "go test ./b"]);
        let changed = packet(&["a/a.go"]);
        let outcome = dirty(FastLanguage::Go, &two, Some(&changed));
        assert_eq!(not_run_line(&outcome, &passing(&two)), None);
        assert_eq!(not_run_line(&outcome, &report_for(&two, &[1, 0])), None);
        assert_eq!(not_run_line(&outcome, &report_for(&two, &[0, 1])), None);
        assert!(
            not_run_line(
                &outcome,
                &report_for(&two, &[VERIFY_STEP_TIMEOUT_EXIT_CODE])
            )
            .is_some()
        );
    }

    #[test]
    fn u31_changes_listed_is_false_only_without_a_packet_and_the_notice_follows_the_pass_line() {
        assert_eq!(
            NO_PACKET_NOTICE,
            "Changed files could not be listed, so this run does not say which of them were checked."
        );
        assert!(!NO_PACKET_NOTICE.contains("passed"));
        assert!(!NO_PACKET_NOTICE.contains("Verification"));

        let one = plan(&["python -m pytest"]);
        let report = passing(&one);
        let without = dirty(FastLanguage::Python, &one, None);
        assert!(!without.changes_listed);
        let quiet = pass_lines(&without, &report, false);
        assert_eq!(quiet.len(), 2);
        assert!(quiet[0].starts_with("Verification passed: 1 check ran"));
        assert_eq!(quiet[1], NO_PACKET_NOTICE);
        assert_eq!(
            pass_lines(&without, &report, true),
            vec![NO_PACKET_NOTICE.to_string()]
        );

        let neutral = fallback_plan(&["git diff --cached --check", "git diff --check"]);
        let ws = dirty(FastLanguage::Go, &neutral, None);
        let lines = pass_lines(&ws, &passing(&neutral), false);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("Only whitespace checks ran and passed"));
        assert_eq!(lines[1], NO_PACKET_NOTICE);

        let with = dirty(FastLanguage::Python, &one, Some(&packet(&["src/a.py"])));
        assert!(with.changes_listed);
        assert_eq!(pass_lines(&with, &report, false).len(), 1);

        let failed = report_for(&one, &[1]);
        assert!(pass_lines(&without, &failed, false).is_empty());
        assert!(pass_lines(&without, &failed, true).is_empty());

        let value = serde_json::to_value(executed_json(&without, &report)).unwrap();
        assert_eq!(value["changesListed"], false);
        let value = serde_json::to_value(executed_json(&with, &report)).unwrap();
        assert!(value.get("changesListed").is_none());
        let value = serde_json::to_value(planned_json(&without)).unwrap();
        assert_eq!(value["changesListed"], false);
    }

    #[test]
    fn no_checks_marker_gives_each_reason_label_for_a_no_checks_outcome() {
        for language in LANGUAGES {
            let clean = classify(language, WorkingTreeMaterial::Clean, &plan(&[]), None);
            assert_eq!(
                no_checks_marker(Some(&clean), false),
                Some("no-examined-changes")
            );
            let unavailable =
                classify(language, WorkingTreeMaterial::Unavailable, &plan(&[]), None);
            assert_eq!(
                no_checks_marker(Some(&unavailable), false),
                Some("git-unavailable")
            );
            let empty = packet(&[]);
            let ignored = dirty(language, &plan(&[]), Some(&empty));
            assert_eq!(
                no_checks_marker(Some(&ignored), false),
                Some("ignored-paths-only")
            );
            let no_steps = dirty(language, &plan(&[]), None);
            assert_eq!(
                no_checks_marker(Some(&no_steps), false),
                Some("no-steps-planned")
            );
        }
        let docs = packet(&["README.md"]);
        let documents = dirty(FastLanguage::Go, &plan(&[]), Some(&docs));
        assert_eq!(
            no_checks_marker(Some(&documents), false),
            Some("documents-only")
        );
    }

    #[test]
    fn no_checks_marker_is_none_for_checked_runs_no_outcome_and_dry_runs() {
        let checks_plan = plan(&["python -m pytest tests/test_a.py"]);
        let checks = dirty(
            FastLanguage::Python,
            &checks_plan,
            Some(&packet(&["src/a.py"])),
        );
        assert_eq!(checks.kind, FastKind::Checks);
        assert!(no_checks_marker(Some(&checks), false).is_none());

        let partly_plan = plan(&["go test ./a"]);
        let partly = dirty(
            FastLanguage::Go,
            &partly_plan,
            Some(&packet(&["a/a.go", "README.md"])),
        );
        assert_eq!(partly.kind, FastKind::PartlyChecked);
        assert!(no_checks_marker(Some(&partly), false).is_none());

        let whitespace = dirty(
            FastLanguage::Python,
            &plan(&["git diff --check"]),
            Some(&packet(&["src/a.py"])),
        );
        assert_eq!(whitespace.kind, FastKind::WhitespaceOnly);
        assert!(no_checks_marker(Some(&whitespace), false).is_none());

        assert!(no_checks_marker(None, false).is_none());

        let no_checks = classify(
            FastLanguage::Python,
            WorkingTreeMaterial::Clean,
            &plan(&[]),
            None,
        );
        assert_eq!(no_checks.kind, FastKind::NoChecks);
        assert!(no_checks_marker(Some(&no_checks), true).is_none());
    }

    fn full_run_report(commands: &[&str], source: PlanSource) -> VerificationReport {
        let steps = commands
            .iter()
            .map(|command| VerificationStep {
                command: command.to_string(),
                description: "step".to_string(),
                timeout_secs: 1,
                shell: false,
                budget_source: None,
            })
            .collect();
        let results = commands
            .iter()
            .map(|command| sample_result(command, 0))
            .collect();
        VerificationReport::new(
            Some(VerificationPlan {
                source: Some(source),
                steps,
                fallback_reason: None,
                refused: false,
            }),
            results,
        )
    }

    #[test]
    fn a_full_run_without_a_test_step_says_so() {
        let report = full_run_report(
            &["git diff --check", "npm run lint", "npm run build"],
            PlanSource::AutoPolicy,
        );
        assert_eq!(
            no_tests_lines(&report, false, false, false, None, || false),
            [
                "Verification passed: 3 checks ran, none of them is known to run tests.",
                "For tests, set verify.mode = \"explicit\" and [[verify.steps]] in config.",
            ]
        );
        let node = no_tests_lines(&report, false, false, false, None, || true);
        assert!(node[1].contains("`test:ci` script"), "{node:?}");
        // Controls: a manual command, configured steps, a quick check.
        assert_eq!(
            no_tests_lines(&report, true, false, false, None, || true),
            Vec::<String>::new()
        );
        assert_eq!(
            no_tests_lines(&report, false, true, false, None, || true),
            Vec::<String>::new()
        );
        assert_eq!(
            no_tests_lines(&report, false, false, true, None, || true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_full_fallback_of_a_fast_run_is_a_full_run() {
        let mut report = full_run_report(&["git diff --check"], PlanSource::AutoPolicy);
        if let Some(plan) = report.plan.as_mut() {
            plan.fallback_reason = Some("fast scope unavailable; running full".to_string());
        }
        assert_eq!(
            no_tests_lines(&report, false, false, true, None, || false).len(),
            2
        );
    }

    #[test]
    fn a_full_run_of_a_quick_check_adds_to_its_lines() {
        for (commands, first) in [
            (
                &["git diff --check", "npm run lint"][..],
                Some("None of these checks is known to run tests."),
            ),
            (&["git diff --check"][..], None),
        ] {
            let mut report = full_run_report(commands, PlanSource::AutoPolicy);
            if let Some(plan) = report.plan.as_mut() {
                plan.fallback_reason = Some("fast scope unavailable; running full".to_string());
            }
            let outcome = report
                .plan
                .as_ref()
                .map(|plan| classify(FastLanguage::Node, WorkingTreeMaterial::Dirty, plan, None));
            let lines = no_tests_lines(&report, false, false, true, outcome.as_ref(), || false);
            let mut want: Vec<&str> = first.into_iter().collect();
            want.push("For tests, set verify.mode = \"explicit\" and [[verify.steps]] in config.");
            assert_eq!(lines, want, "{commands:?}");
        }
    }

    #[test]
    fn a_full_run_with_tests_or_own_steps_keeps_its_line() {
        for command in [
            "cargo test --workspace --all-features",
            "cargo nextest run --workspace --all-features",
            "deno test --cached-only",
            "deno task test:ci",
            "python -m pytest",
            "go test ./...",
            "npm run test",
            "pnpm run test:ci",
            "yarn run test",
            "bun run test",
        ] {
            let report = full_run_report(&["git diff --check", command], PlanSource::AutoPolicy);
            assert_eq!(
                no_tests_lines(&report, false, false, false, None, || false),
                Vec::<String>::new(),
                "{command}"
            );
        }
        let explicit = full_run_report(&["git diff --check"], PlanSource::ExplicitConfig);
        assert_eq!(
            no_tests_lines(&explicit, false, false, false, None, || false),
            Vec::<String>::new()
        );
        for description in ["From rules: x", "Predicted impact (y) on z"] {
            let mut rules = full_run_report(&["git diff --check"], PlanSource::AutoPolicy);
            if let Some(plan) = rules.plan.as_mut() {
                plan.steps[0].description = description.to_string();
            }
            assert_eq!(
                no_tests_lines(&rules, false, false, false, None, || false),
                Vec::<String>::new(),
                "{description}"
            );
        }
        let mut failed = full_run_report(&["git diff --check"], PlanSource::AutoPolicy);
        failed.overall_pass = false;
        assert_eq!(
            no_tests_lines(&failed, false, false, false, None, || false),
            Vec::<String>::new()
        );
    }

    #[cfg(feature = "web")]
    #[test]
    fn health_message_clauses_match_the_fast_outcome_lines() {
        let clean = classify(
            FastLanguage::Python,
            WorkingTreeMaterial::Clean,
            &plan(&[]),
            None,
        );
        let unavailable = classify(
            FastLanguage::Python,
            WorkingTreeMaterial::Unavailable,
            &plan(&[]),
            None,
        );
        let empty = packet(&[]);
        let ignored = dirty(FastLanguage::Go, &plan(&[]), Some(&empty));
        let source = packet(&["src/app.py"]);
        let no_steps = dirty(FastLanguage::Python, &plan(&[]), Some(&source));
        let prefix = "The latest verification run ran no checks: ";
        let fixed = [
            (&clean, "no-examined-changes"),
            (&unavailable, "git-unavailable"),
            (&ignored, "ignored-paths-only"),
            (&no_steps, "no-steps-planned"),
        ];
        for (outcome, label) in fixed {
            let line = line_of(outcome);
            let clause = line.strip_prefix("No checks ran: ").expect("line prefix");
            assert_eq!(
                crate::verify::no_checks::health_message(label),
                format!("{prefix}{clause}"),
                "{label}"
            );
        }
        let docs = packet(&["README.md"]);
        let documents = dirty(FastLanguage::Go, &plan(&[]), Some(&docs));
        let line = line_of(&documents).replace(" (README.md)", "");
        let clause = line.strip_prefix("No checks ran: ").expect("line prefix");
        assert_eq!(
            crate::verify::no_checks::health_message("documents-only"),
            format!("{prefix}{clause}")
        );
        assert_eq!(
            crate::verify::no_checks::health_message("no-examined-changes"),
            "The latest verification run ran no checks: the fast check found no uncommitted changes that it examines. Committed changes are not checked."
        );
        assert_eq!(
            crate::verify::no_checks::health_message("documents-only"),
            "The latest verification run ran no checks: the changes the fast check examines are documents or images. It has no check for them."
        );
        assert_eq!(
            crate::verify::no_checks::health_message("ignored-paths-only"),
            "The latest verification run ran no checks: the changed files the fast check found are all in locations it does not examine (the watch ignore list or an exempt directory)."
        );
        assert_eq!(
            crate::verify::no_checks::health_message("git-unavailable"),
            "The latest verification run ran no checks: this directory is not a git repository, or git could not open it, so no changed files were examined."
        );
        assert_eq!(
            crate::verify::no_checks::health_message("no-steps-planned"),
            "The latest verification run ran no checks: the fast check planned no steps for these changes."
        );
        assert_eq!(
            crate::verify::no_checks::health_message("something-else"),
            "The latest verification run ran no checks."
        );
    }

    #[test]
    fn node_zero_step_outcomes_cover_every_no_checks_reason() {
        let zero = plan(&[]);
        let clean = classify(FastLanguage::Node, WorkingTreeMaterial::Clean, &zero, None);
        assert_eq!(clean.reason, Some(NoChecksReason::NoExaminedChanges));
        let unavailable = classify(
            FastLanguage::Node,
            WorkingTreeMaterial::Unavailable,
            &zero,
            None,
        );
        assert_eq!(unavailable.reason, Some(NoChecksReason::GitUnavailable));
        let docs = dirty(
            FastLanguage::Node,
            &zero,
            Some(&packet(&["docs/b.md", "README.md", "docs/b.md"])),
        );
        assert_eq!(docs.reason, Some(NoChecksReason::DocumentsOnly));
        assert_eq!(docs.unchecked_paths, vec!["README.md", "docs/b.md"]);
        let ignored = dirty(FastLanguage::Node, &zero, Some(&ImpactPacket::default()));
        assert_eq!(ignored.reason, Some(NoChecksReason::IgnoredPathsOnly));
        let source = dirty(FastLanguage::Node, &zero, Some(&packet(&["src/app.js"])));
        assert_eq!(source.reason, Some(NoChecksReason::NoStepsPlanned));
        let non_document = dirty(
            FastLanguage::Node,
            &zero,
            Some(&packet(&["docs/notes.txt"])),
        );
        assert_eq!(non_document.reason, Some(NoChecksReason::NoStepsPlanned));
        let renamed = dirty(
            FastLanguage::Node,
            &zero,
            Some(&packet_of(vec![change("docs/a.md", Some("src/a.js"))])),
        );
        assert_eq!(renamed.reason, Some(NoChecksReason::NoStepsPlanned));
        let none = dirty(FastLanguage::Node, &zero, None);
        assert_eq!(none.reason, Some(NoChecksReason::NoStepsPlanned));
    }

    #[test]
    fn node_checks_partly_checked_and_whitespace_only_outcomes() {
        let one = plan(&["node --test src/a.test.js"]);
        let checks = dirty(FastLanguage::Node, &one, Some(&packet(&["src/a.js"])));
        assert_eq!(checks.kind, FastKind::Checks);
        let partly = dirty(
            FastLanguage::Node,
            &one,
            Some(&packet(&["src/a.js", "README.md"])),
        );
        assert_eq!(partly.kind, FastKind::PartlyChecked);
        assert_eq!(partly.unchecked_paths, vec!["README.md"]);
        let neutral = plan(&["git diff --cached --check", "git diff --check"]);
        let whitespace = dirty(FastLanguage::Node, &neutral, Some(&packet(&["src/a.js"])));
        assert_eq!(whitespace.kind, FastKind::WhitespaceOnly);
    }

    #[test]
    fn node_pass_lines_name_the_check_the_documents_and_the_node_scripts() {
        let one = plan(&["node --test src/a.test.js"]);
        let checks_outcome = dirty(FastLanguage::Node, &one, Some(&packet(&["src/a.js"])));
        assert_eq!(
            pass_lines(&checks_outcome, &passing(&one), false),
            vec![
                "Verification passed: 1 check ran and succeeded (node --test src/a.test.js)."
                    .to_string()
            ]
        );
        let partly = dirty(
            FastLanguage::Node,
            &one,
            Some(&packet(&["src/a.js", "README.md"])),
        );
        assert_eq!(
            pass_lines(&partly, &passing(&one), false),
            vec![
                "Verification passed: 1 check ran and succeeded (node --test src/a.test.js)."
                    .to_string(),
                "Not checked: README.md (documents or images; no test or lint step covers them)."
                    .to_string(),
            ]
        );
        let neutral = plan(&["git diff --cached --check", "git diff --check"]);
        let whitespace = dirty(FastLanguage::Node, &neutral, Some(&packet(&["src/a.js"])));
        assert_eq!(
            pass_lines(&whitespace, &passing(&neutral), false),
            vec![
                "Only whitespace checks ran and passed (git diff --cached --check; git diff --check). No Node scripts (lint, test:ci, test or build) were planned for this project."
                    .to_string()
            ]
        );
        let zero = plan(&[]);
        let no_checks = [
            classify(FastLanguage::Node, WorkingTreeMaterial::Clean, &zero, None),
            classify(
                FastLanguage::Node,
                WorkingTreeMaterial::Unavailable,
                &zero,
                None,
            ),
            dirty(FastLanguage::Node, &zero, Some(&packet(&["README.md"]))),
            dirty(FastLanguage::Node, &zero, Some(&ImpactPacket::default())),
            dirty(FastLanguage::Node, &zero, Some(&packet(&["src/a.js"]))),
        ];
        for outcome in &no_checks {
            let lines = pass_lines(outcome, &passing(&zero), false);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].starts_with("No checks ran:"), "{lines:?}");
            assert!(!lines[0].contains("passed"), "{lines:?}");
            assert!(!lines[0].contains("Verification"), "{lines:?}");
        }
    }

    #[test]
    fn node_outcome_json_carries_language_node_in_both_builders() {
        let one = plan(&["node --test src/a.test.js"]);
        let outcome = dirty(FastLanguage::Node, &one, Some(&packet(&["src/a.js"])));
        let planned = serde_json::to_value(planned_json(&outcome)).expect("planned json");
        assert_eq!(planned["language"], "node");
        let executed =
            serde_json::to_value(executed_json(&outcome, &passing(&one))).expect("executed json");
        assert_eq!(executed["language"], "node");
    }

    #[test]
    fn not_examined_names_a_few_files_and_is_silent_without_any() {
        assert_eq!(not_examined_line(&[]), None);
        assert_eq!(not_examined_json(&[]), (None, Vec::new()));
        let paths: Vec<String> = (0..25).map(|n| format!("f{n:02}.rb")).collect();
        assert_eq!(
            not_examined_line(&paths).as_deref(),
            Some(
                "Not examined: f00.rb, f01.rb, f02.rb, f03.rb, f04.rb and 20 more (the fast check has no rule for these files)."
            )
        );
        let (count, shown) = not_examined_json(&paths);
        assert_eq!(count, Some(25));
        assert_eq!(shown.len(), 20);
    }
}
