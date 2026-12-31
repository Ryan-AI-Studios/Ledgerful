//! Shared runner evidence: recognise a test-runner step from its argv, take
//! the runner's evidence into an exclusive per-invocation folder, parse the
//! counts and judge whether any test actually ran.

use crate::config::model::credentials;
use crate::exec::ExecutionResult;
use crate::verify::plan::{PlanSource, VerificationPlan, VerifyScope};
use serde::Deserialize;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use std::cell::Cell;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

// ---- layer 1: recognition -------------------------------------------------

pub(crate) const REPORT_DIR: &str = ".ledgerful/tmp/runner-reports";
pub(crate) const OUTPUT_FILE_FLAG: &str = "--outputFile=";
pub(crate) const REPORTER_FLAG: &str = "--reporter=./";
pub(crate) const VITEST_ENTRY: &str = "node_modules/vitest/vitest.mjs";
pub(crate) const REPORTER_FILE_PREFIX: &str = "reporter-";
pub(crate) const RECEIPT_FILE_PREFIX: &str = "receipt-";
pub(crate) const MAX_REPORT_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MAX_RECEIPT_BYTES: u64 = 4096;
pub(crate) const MAX_PACKAGE_BYTES: u64 = 1_048_576;
pub(crate) const MAX_SETTINGS_BYTES: u64 = 1_048_576;
pub(crate) const VITEST_LOOKUP_NAMES: [&str; 12] = [
    "vitest.config.ts",
    "vitest.config.mts",
    "vitest.config.cts",
    "vitest.config.js",
    "vitest.config.mjs",
    "vitest.config.cjs",
    "vite.config.ts",
    "vite.config.mts",
    "vite.config.cts",
    "vite.config.js",
    "vite.config.mjs",
    "vite.config.cjs",
];
pub(crate) const MOCHA_ENTRY: &str = "node_modules/mocha/bin/mocha.js";
/// Every flag after the first two switches off something a default run must not
/// do. `min` prints one summary and no report file (0702 trials).
pub(crate) const MOCHA_FLAGS: [&str; 7] = [
    "--forbid-only",
    "--fail-zero",
    "--no-watch",
    "--no-dry-run",
    "--no-delay",
    "--no-invert",
    "--reporter=min",
];
/// The releases tried in 0702 are 11.0.0, 11.8.0, 12.0.0 and 12.0.3; the ones
/// between them are planned without a trial.
const MOCHA_MIN: (u64, u64, u64) = (11, 0, 0);
const MOCHA_MAX: (u64, u64, u64) = (12, 0, 3);
const MOCHA_SETTINGS_NAMES: [&str; 7] = [
    ".mocharc.js",
    ".mocharc.cjs",
    ".mocharc.mjs",
    ".mocharc.json",
    ".mocharc.jsonc",
    ".mocharc.yaml",
    ".mocharc.yml",
];
pub(crate) const JEST_ENTRY: &str = "node_modules/jest/bin/jest.js";
/// Every flag after the first two takes back a project setting that would skip,
/// widen or excuse a run (0700 trials).
pub(crate) const JEST_FLAGS: [&str; 11] = [
    "--ci",
    "--no-watchman",
    "--passWithNoTests=false",
    "--coverage=false",
    "--lastCommit=false",
    "--listTests=false",
    "--onlyFailures=false",
    "--watchAll=false",
    "--testNamePattern=",
    "--testFailureExitCode=1",
    "--json",
];
const JEST_RELATED_FLAG: &str = "--findRelatedTests";
/// The releases tried in 0700 are 28.0.0, 28.1.3, 29.7.0, 30.0.0 and 30.5.2; the
/// ones between them are planned without a trial.
const JEST_MIN: (u64, u64, u64) = (28, 0, 0);
const JEST_MAX: (u64, u64, u64) = (30, 5, 2);
/// How Jest starts its answer when no test imports the file.
const JEST_NO_TESTS: &str = "No tests found, exiting with code 1";
const MAX_SETTINGS_PARENTS: usize = 64;
/// What `--reporter=min` prints before the test output.
const MOCHA_CLEAR_SCREEN: &str = "\u{1b}[2J\u{1b}[1;3H";
const MAX_ORDINAL: u32 = 9999;
const INVOCATION_RETRIES: u32 = 16;

#[derive(Debug)]
pub(crate) struct VitestRelease {
    pub(crate) version: &'static str,
    pub(crate) extra_flags: &'static [&'static str],
    pub(crate) settings_walk_up: bool,
}

pub(crate) static VITEST_RELEASES: [VitestRelease; 2] = [
    VitestRelease {
        version: "4.1.12",
        extra_flags: &[],
        settings_walk_up: true,
    },
    VitestRelease {
        version: "5.1.2",
        extra_flags: &["--fsModuleCache=false"],
        settings_walk_up: false,
    },
];

pub(crate) const VITEST_BASE_FLAGS: [&str; 9] = [
    "--run",
    "--passWithNoTests=false",
    "--update=none",
    "--testNamePattern=.",
    "--clearCache=false",
    "--no-listTags",
    "--standalone=false",
    "--dangerouslyIgnoreUnhandledErrors=false",
    "--allowOnly=false",
];

pub(crate) fn vitest_flag_list(release: &VitestRelease, ordinal: u32) -> Vec<String> {
    let mut flags: Vec<String> = VITEST_BASE_FLAGS
        .iter()
        .map(|flag| (*flag).to_string())
        .collect();
    flags.extend(release.extra_flags.iter().map(|flag| (*flag).to_string()));
    flags.push("--reporter=default".to_string());
    flags.push("--reporter=json".to_string());
    flags.push(format!(
        "{OUTPUT_FILE_FLAG}{REPORT_DIR}/vitest-{ordinal}.json"
    ));
    flags.push(format!(
        "{REPORTER_FLAG}{REPORT_DIR}/reporter-{ordinal}.mjs"
    ));
    flags
}

pub(crate) const VITEST_RECEIPT_REPORTER: &str = r"// Ledgerful run receipt reporter. Fixed text: the Engine writes exactly these bytes.
import fs from 'node:fs';
import url from 'node:url';

const MODULE_NAME = /^reporter-([0-9a-f]{32})\.mjs$/;

function refuse(why) {
  throw new Error('ledgerful receipt reporter: ' + why);
}

export default class LedgerfulReceiptReporter {
  onInit(ctx) {
    const self = url.fileURLToPath(import.meta.url);
    const cut = Math.max(self.lastIndexOf('/'), self.lastIndexOf('\\'));
    const found = MODULE_NAME.exec(self.slice(cut + 1));
    if (!found) refuse('unexpected module name');
    if (!ctx || typeof ctx.version !== 'string') refuse('no version');
    if (!ctx.config || typeof ctx.config !== 'object') refuse('no config');
    if (!ctx.state || typeof ctx.state !== 'object') refuse('no state');
    if (!Array.isArray(ctx.projects) || ctx.projects.length === 0) refuse('no projects');
    const major = Number.parseInt(ctx.version, 10);
    if (major !== 4 && major !== 5) refuse('unsupported release');
    const configs = [ctx.config];
    for (const project of ctx.projects) {
      if (!project || !project.config || typeof project.config !== 'object') refuse('no project config');
      configs.push(project.config);
    }
    let typecheck = false;
    let cache = false;
    for (const config of configs) {
      if (!config.typecheck || typeof config.typecheck !== 'object') refuse('no typecheck settings');
      if (config.typecheck.enabled) typecheck = true;
      if (major === 5 && config.fsModuleCache === true) cache = true;
      if (major === 4 && config.experimental && config.experimental.fsModuleCache === true) cache = true;
    }
    const receipt = {
      schema: 1,
      token: found[1],
      version: ctx.version,
      configuredReplay: Boolean(ctx.config.mergeReports),
      stateReplay: Boolean(ctx.state.blobs),
      typecheck: typecheck,
      fsModuleCache: cache,
    };
    fs.writeFileSync(self.slice(0, cut + 1) + 'receipt-' + found[1] + '.json', JSON.stringify(receipt) + '\n', { flag: 'wx' });
  }
}
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvidenceSource {
    ReportFile { stem: &'static str, ordinal: u32 },
    CapturedStdout,
}

impl EvidenceSource {
    fn destination(&self) -> Option<(&'static str, u32)> {
        match self {
            Self::ReportFile { stem, ordinal } => Some((*stem, *ordinal)),
            Self::CapturedStdout => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct RunnerKind {
    pub(crate) display: &'static str,
    pub(crate) recognise: fn(&[String]) -> RunnerRecognition,
    pub(crate) parse: fn(&RunnerEvidence<'_>) -> Result<TestCounts, ParseFault>,
    pub(crate) reporter_source: Option<&'static str>,
}

#[derive(Debug)]
pub(crate) struct RunnerStep {
    pub(crate) kind: &'static RunnerKind,
    pub(crate) source: EvidenceSource,
    pub(crate) expected_version: &'static str,
    /// The Mocha or Jest this run started with; see `pin_installs`.
    pub(crate) installed: Option<InstalledCopy>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstalledCopy {
    version: String,
    folder: PathBuf,
}

#[derive(Debug)]
pub(crate) enum RunnerRecognition {
    Unrelated,
    Runner(RunnerStep),
    Malformed(String),
}

static VITEST: RunnerKind = RunnerKind {
    display: "Vitest",
    recognise: vitest_recognise,
    parse: vitest_parse,
    reporter_source: Some(VITEST_RECEIPT_REPORTER),
};

static MOCHA: RunnerKind = RunnerKind {
    display: "Mocha",
    recognise: mocha_recognise,
    parse: mocha_parse,
    reporter_source: None,
};

static JEST: RunnerKind = RunnerKind {
    display: "Jest",
    recognise: jest_recognise,
    parse: jest_parse,
    reporter_source: None,
};

static RUNNER_KINDS: [&RunnerKind; 3] = [&VITEST, &MOCHA, &JEST];

pub(crate) fn recognise(args: &[String]) -> RunnerRecognition {
    for kind in RUNNER_KINDS {
        let answer = (kind.recognise)(args);
        if !matches!(answer, RunnerRecognition::Unrelated) {
            return answer;
        }
    }
    RunnerRecognition::Unrelated
}

fn vitest_recognise(args: &[String]) -> RunnerRecognition {
    let Some(first) = args.first() else {
        return RunnerRecognition::Unrelated;
    };
    let normalized = first.replace('\\', "/").to_ascii_lowercase();
    if !(normalized.contains("vitest.mjs") || normalized.contains("node_modules/vitest")) {
        return RunnerRecognition::Unrelated;
    }
    if first != VITEST_ENTRY {
        return RunnerRecognition::Malformed("entry path is not the planned form".to_string());
    }
    if args.get(1).map(String::as_str) != Some("related") {
        return RunnerRecognition::Malformed("not a related run".to_string());
    }
    let Some(file) = args.get(2) else {
        return RunnerRecognition::Malformed("not a related run".to_string());
    };
    if file.is_empty() || file.starts_with('-') {
        return RunnerRecognition::Malformed("not a related run".to_string());
    }
    let flag_args = &args[3..];
    let report_args: Vec<&String> = flag_args
        .iter()
        .filter(|arg| arg.starts_with(OUTPUT_FILE_FLAG))
        .collect();
    if report_args.len() != 1 {
        return RunnerRecognition::Malformed("missing or malformed report argument".to_string());
    }
    let Some(ordinal) = report_ordinal(report_args[0], "vitest") else {
        return RunnerRecognition::Malformed("missing or malformed report argument".to_string());
    };
    for release in VITEST_RELEASES.iter() {
        let planned = vitest_flag_list(release, ordinal);
        if flag_args == planned.as_slice() {
            return RunnerRecognition::Runner(RunnerStep {
                kind: &VITEST,
                source: EvidenceSource::ReportFile {
                    stem: "vitest",
                    ordinal,
                },
                expected_version: release.version,
                installed: None,
            });
        }
    }
    RunnerRecognition::Malformed("flags are not a planned Vitest flag list".to_string())
}

/// One path segment that no runner, shell or glob reads as anything else: starts with an ASCII letter, digit or `_`, holds only
/// ASCII letters, digits, `.`, `_` and `-`, and no two dots in a row.
fn is_safe_segment(segment: &str) -> bool {
    segment
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric() || first == '_')
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        && !segment.contains("..")
}

pub(crate) fn is_safe_path(path: &str) -> bool {
    path.split('/').all(is_safe_segment)
}

fn mocha_recognise(args: &[String]) -> RunnerRecognition {
    let Some(first) = args.first() else {
        return RunnerRecognition::Unrelated;
    };
    let normalized = first.replace('\\', "/").to_ascii_lowercase();
    if !normalized.contains("node_modules/mocha/") {
        return RunnerRecognition::Unrelated;
    }
    if first != MOCHA_ENTRY {
        return RunnerRecognition::Malformed("entry path is not the planned form".to_string());
    }
    let rest = &args[1..];
    if rest.len() < MOCHA_FLAGS.len() || rest[..MOCHA_FLAGS.len()] != MOCHA_FLAGS {
        return RunnerRecognition::Malformed(
            "flags are not the planned Mocha flag list".to_string(),
        );
    }
    let files = &rest[MOCHA_FLAGS.len()..];
    if files.is_empty() || !files.iter().all(|file| is_safe_path(file)) {
        return RunnerRecognition::Malformed(
            "test files are not planned relative paths".to_string(),
        );
    }
    RunnerRecognition::Runner(RunnerStep {
        kind: &MOCHA,
        source: EvidenceSource::CapturedStdout,
        expected_version: "",
        installed: None,
    })
}

/// The planned arguments after `node`, for one changed file.
pub(crate) fn jest_arguments(file: &str, ordinal: u32) -> Vec<String> {
    let mut args = vec![JEST_ENTRY.to_string()];
    args.extend(JEST_FLAGS.iter().map(|flag| (*flag).to_string()));
    args.push(format!(
        "{OUTPUT_FILE_FLAG}{REPORT_DIR}/jest-{ordinal}.json"
    ));
    args.push(JEST_RELATED_FLAG.to_string());
    args.push(file.to_string());
    args
}

fn jest_recognise(args: &[String]) -> RunnerRecognition {
    let Some(first) = args.first() else {
        return RunnerRecognition::Unrelated;
    };
    let normalized = first.replace('\\', "/").to_ascii_lowercase();
    if !normalized.contains("node_modules/jest/") {
        return RunnerRecognition::Unrelated;
    }
    if first != JEST_ENTRY {
        return RunnerRecognition::Malformed("entry path is not the planned form".to_string());
    }
    let ordinal = args
        .get(1 + JEST_FLAGS.len())
        .and_then(|arg| report_ordinal(arg, "jest"));
    let Some(ordinal) = ordinal else {
        return RunnerRecognition::Malformed("missing or malformed report argument".to_string());
    };
    let Some(file) = args.last().filter(|file| is_safe_path(file)) else {
        return RunnerRecognition::Malformed(
            "the changed file is not a planned relative path".to_string(),
        );
    };
    if args != jest_arguments(file, ordinal) {
        return RunnerRecognition::Malformed(
            "flags are not the planned Jest flag list".to_string(),
        );
    }
    RunnerRecognition::Runner(RunnerStep {
        kind: &JEST,
        source: EvidenceSource::ReportFile {
            stem: "jest",
            ordinal,
        },
        expected_version: "",
        installed: None,
    })
}

/// True when a planned Jest step failed because Jest found no test for the file.
pub(crate) fn is_jest_without_tests(command: &str, exit_code: i32, stderr: &str) -> bool {
    let mut words = command.split_whitespace().map(str::to_string);
    exit_code == 1
        && words.next().as_deref() == Some("node")
        && matches!(
            jest_recognise(&words.collect::<Vec<_>>()),
            RunnerRecognition::Runner(_)
        )
        && stderr.lines().any(|line| line == JEST_NO_TESTS)
}

fn report_ordinal(arg: &str, stem: &str) -> Option<u32> {
    let prefix = format!("{OUTPUT_FILE_FLAG}{REPORT_DIR}/{stem}-");
    let rest = arg.strip_prefix(prefix.as_str())?.strip_suffix(".json")?;
    if rest.is_empty() || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if rest.len() > 1 && rest.starts_with('0') {
        return None;
    }
    let ordinal = rest.parse::<u32>().ok()?;
    if (1..=MAX_ORDINAL).contains(&ordinal) {
        Some(ordinal)
    } else {
        None
    }
}

pub(crate) fn applies(
    manual_requested: bool,
    scope: VerifyScope,
    plan: Option<&VerificationPlan>,
) -> bool {
    !manual_requested
        && scope.is_fast()
        && matches!(
            plan,
            Some(found)
                if found.source == Some(PlanSource::AutoPolicy)
                    && found.fallback_reason.is_none()
                    && !found.refused
        )
}

// ---- layer 2: evidence acquisition ---------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FileRead {
    Bytes(Vec<u8>),
    Missing,
    Unreadable,
}

#[derive(Debug)]
pub(crate) struct ReceiptExpectation {
    pub(crate) token: String,
    pub(crate) version: &'static str,
}

#[derive(Debug)]
pub(crate) enum RunnerEvidence<'a> {
    ReportJson {
        report: &'a FileRead,
        receipt: &'a FileRead,
        expect: &'a ReceiptExpectation,
    },
    Stdout(&'a str),
}

#[derive(Debug)]
pub(crate) enum OwnedEvidence {
    ReportJson {
        report: FileRead,
        receipt: FileRead,
        expect: ReceiptExpectation,
    },
    Stdout(String),
}

impl OwnedEvidence {
    pub(crate) fn as_evidence(&self) -> RunnerEvidence<'_> {
        match self {
            Self::ReportJson {
                report,
                receipt,
                expect,
            } => RunnerEvidence::ReportJson {
                report,
                receipt,
                expect,
            },
            Self::Stdout(text) => RunnerEvidence::Stdout(text.as_str()),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ReportInvocation {
    root: PathBuf,
    folder: PathBuf,
    rel: String,
    written: Vec<String>,
    tokens: Vec<(u32, String)>,
    identity: DirIdentity,
    abandoned: Cell<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirIdentity {
    volume: u64,
    file: u128,
}

static INVOCATION_COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_invocation_id() -> String {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = INVOCATION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{pid:x}-{nanos:x}-{counter:x}")
}

fn ensure_report_parent(cwd: &Path) -> Result<PathBuf, String> {
    let mut current = cwd.to_path_buf();
    for component in [".ledgerful", "tmp", "runner-reports"] {
        current.push(component);
        let meta = match std::fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::create_dir(&current) {
                    Ok(()) => {}
                    Err(create_error)
                        if create_error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(create_error) => {
                        return Err(format!(
                            "could not create the test report folder {}: {create_error}",
                            current.display()
                        ));
                    }
                }
                match std::fs::symlink_metadata(&current) {
                    Ok(meta) => meta,
                    Err(error) => {
                        return Err(format!(
                            "could not inspect the test report folder {}: {error}",
                            current.display()
                        ));
                    }
                }
            }
            Err(error) => {
                return Err(format!(
                    "could not inspect the test report folder {}: {error}",
                    current.display()
                ));
            }
        };
        if !meta.file_type().is_dir() || is_link_or_reparse(&meta) {
            return Err(format!(
                "the test report folder {} is not a plain directory",
                current.display()
            ));
        }
    }
    Ok(current)
}

impl ReportInvocation {
    pub(crate) fn create(cwd: &Path, root: &Path) -> Result<ReportInvocation, String> {
        let cwd_canonical = dunce::canonicalize(cwd);
        let root_canonical = dunce::canonicalize(root);
        let same = matches!(
            (&cwd_canonical, &root_canonical),
            (Ok(left), Ok(right)) if left == right
        );
        if !same {
            return Err(format!(
                "test-runner steps run from the repository root; run ledgerful verify from {} (current folder: {})",
                root.display(),
                cwd.display()
            ));
        }
        let canonical_root = match std::fs::canonicalize(root) {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "could not resolve the repository root {}: {error}",
                    root.display()
                ));
            }
        };
        let reports_parent = ensure_report_parent(cwd)?;
        let mut created: Option<(String, PathBuf)> = None;
        for _ in 0..INVOCATION_RETRIES {
            let id = new_invocation_id();
            let rel = format!("{REPORT_DIR}/{id}");
            let folder = reports_parent.join(&id);
            match std::fs::create_dir(&folder) {
                Ok(()) => {
                    created = Some((rel, folder));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!(
                        "could not create the test report folder {}: {error}",
                        folder.display()
                    ));
                }
            }
        }
        let Some((rel, folder)) = created else {
            return Err("could not create an exclusive test report folder".to_string());
        };
        let canonical_folder = match std::fs::canonicalize(&folder) {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "could not resolve the test report folder {}: {error}",
                    folder.display()
                ));
            }
        };
        let identity = report_folder_identity(&canonical_folder)?;
        verify_created_folder(&folder, &canonical_root, &rel)?;
        Ok(ReportInvocation {
            root: canonical_root,
            folder: canonical_folder,
            rel,
            written: Vec::new(),
            tokens: Vec::new(),
            identity,
            abandoned: Cell::new(false),
        })
    }

    pub(crate) fn prepare_step(
        &mut self,
        args: &mut [String],
        step: &RunnerStep,
    ) -> Result<(), String> {
        let Some((stem, ordinal)) = step.source.destination() else {
            return Ok(());
        };
        // An earlier step can have replaced the folder: write nothing there.
        if self.abandoned.get() || !self.revalidate_chain() {
            self.abandoned.set(true);
            return Err(format!(
                "{}'s test report folder changed before the step was prepared",
                step.kind.display
            ));
        }
        let report_name = format!("{stem}-{ordinal}.json");
        let output_index =
            single_argument_index(args, OUTPUT_FILE_FLAG, step.kind.display, "report")?;
        let Some(reporter_source) = step.kind.reporter_source else {
            let report_rel = format!("{}/{}", self.rel, report_name);
            ensure_destination_absent(
                &self.folder.join(&report_name),
                &report_rel,
                step.kind.display,
            )?;
            args[output_index] = format!("{OUTPUT_FILE_FLAG}{report_rel}");
            if !self.revalidate_chain() {
                self.abandoned.set(true);
                return Err(format!(
                    "{}'s test report folder changed while the step was prepared",
                    step.kind.display
                ));
            }
            self.written.push(report_name);
            return Ok(());
        };
        let reporter_index =
            single_argument_index(args, REPORTER_FLAG, step.kind.display, "reporter module")?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let module_name = format!("{REPORTER_FILE_PREFIX}{token}.mjs");
        let receipt_name = format!("{RECEIPT_FILE_PREFIX}{token}.json");
        let report_rel = format!("{}/{}", self.rel, report_name);
        let module_rel = format!("{}/{}", self.rel, module_name);
        let receipt_rel = format!("{}/{}", self.rel, receipt_name);
        args[output_index] = format!("{OUTPUT_FILE_FLAG}{report_rel}");
        args[reporter_index] = format!("{REPORTER_FLAG}{module_rel}");
        ensure_destination_absent(
            &self.folder.join(&report_name),
            &report_rel,
            step.kind.display,
        )?;
        ensure_destination_absent(
            &self.folder.join(&module_name),
            &module_rel,
            step.kind.display,
        )?;
        ensure_destination_absent(
            &self.folder.join(&receipt_name),
            &receipt_rel,
            step.kind.display,
        )?;
        let module_path = self.folder.join(&module_name);
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&module_path)
        {
            Ok(file) => file,
            Err(error) => {
                return Err(format!(
                    "{}'s run receipt module could not be written: {error}",
                    step.kind.display
                ));
            }
        };
        // Recorded at once, so that every later error still removes the file.
        self.written.push(module_name.clone());
        if let Err(error) = file.write_all(reporter_source.as_bytes()) {
            return Err(format!(
                "{}'s run receipt module could not be written: {error}",
                step.kind.display
            ));
        }
        if let Err(error) = file.sync_all() {
            return Err(format!(
                "{}'s run receipt module could not be written: {error}",
                step.kind.display
            ));
        }
        drop(file);
        let mut verify_file = match credentials::open_no_follow(&module_path) {
            Ok(file) => file,
            Err(_) => {
                return Err(format!(
                    "{}'s run receipt module could not be verified",
                    step.kind.display
                ));
            }
        };
        if credentials::handle_is_regular_file(&verify_file).is_err() {
            return Err(format!(
                "{}'s run receipt module could not be verified",
                step.kind.display
            ));
        }
        let expected_final = self.folder.join(&module_name);
        match credentials::handle_final_path(&verify_file) {
            Some(Some(actual)) => {
                if actual != expected_final {
                    return Err(format!(
                        "{}'s run receipt module could not be verified",
                        step.kind.display
                    ));
                }
            }
            Some(None) => {}
            None => {
                return Err(format!(
                    "{}'s run receipt module could not be verified",
                    step.kind.display
                ));
            }
        }
        let mut module_bytes = Vec::new();
        if verify_file.read_to_end(&mut module_bytes).is_err()
            || module_bytes != reporter_source.as_bytes()
        {
            return Err(format!(
                "{}'s run receipt module could not be verified",
                step.kind.display
            ));
        }
        if !self.revalidate_chain() {
            self.abandoned.set(true);
            return Err(format!(
                "{}'s test report folder changed while the step was prepared",
                step.kind.display
            ));
        }
        self.written.push(report_name);
        self.written.push(receipt_name);
        self.tokens.push((ordinal, token));
        Ok(())
    }

    pub(crate) fn acquire(
        &self,
        step: &RunnerStep,
        result: &ExecutionResult,
    ) -> Result<OwnedEvidence, String> {
        debug_assert_eq!(
            result.exit_code, 0,
            "evidence is acquired only after a clean exit"
        );
        match step.source {
            EvidenceSource::ReportFile { stem, ordinal } => {
                self.acquire_report_file(step, stem, ordinal)
            }
            EvidenceSource::CapturedStdout => {
                if result.truncated {
                    Err(format!(
                        "{}'s output was cut before its test summary",
                        step.kind.display
                    ))
                } else {
                    Ok(OwnedEvidence::Stdout(result.stdout.clone()))
                }
            }
        }
    }

    fn acquire_report_file(
        &self,
        step: &RunnerStep,
        stem: &'static str,
        ordinal: u32,
    ) -> Result<OwnedEvidence, String> {
        let report_rel = format!("{}/{stem}-{ordinal}.json", self.rel);
        let replaced = || {
            format!(
                "the test report folder {report_rel} changed while {} ran",
                step.kind.display
            )
        };
        if self.abandoned.get() || !self.revalidate_chain() {
            self.abandoned.set(true);
            return Err(replaced());
        }
        let token = self.token_for(ordinal).map(str::to_string);
        let mut receipt = match &token {
            Some(token) => {
                let path = self
                    .folder
                    .join(format!("{RECEIPT_FILE_PREFIX}{token}.json"));
                read_bounded(&path, MAX_RECEIPT_BYTES, &path)
            }
            None => FileRead::Missing,
        };
        let report_file = self.folder.join(format!("{stem}-{ordinal}.json"));
        let report = read_bounded(&report_file, MAX_REPORT_BYTES, &report_file);
        if let (Some(reporter_source), Some(token)) = (step.kind.reporter_source, token.as_deref())
        {
            let module_file = self
                .folder
                .join(format!("{REPORTER_FILE_PREFIX}{token}.mjs"));
            let module = read_bounded(&module_file, MAX_RECEIPT_BYTES, &module_file);
            let module_matches = match &module {
                FileRead::Bytes(bytes) => bytes.as_slice() == reporter_source.as_bytes(),
                FileRead::Missing | FileRead::Unreadable => false,
            };
            if !module_matches {
                receipt = FileRead::Unreadable;
            }
        }
        if !self.revalidate_chain() {
            self.abandoned.set(true);
            return Err(replaced());
        }
        if let Some(token) = token.as_deref() {
            remove_regular_file_if_present(
                &self
                    .folder
                    .join(format!("{RECEIPT_FILE_PREFIX}{token}.json")),
            );
            remove_regular_file_if_present(
                &self
                    .folder
                    .join(format!("{REPORTER_FILE_PREFIX}{token}.mjs")),
            );
        }
        remove_regular_file_if_present(&report_file);
        Ok(OwnedEvidence::ReportJson {
            report,
            receipt,
            expect: ReceiptExpectation {
                token: token.unwrap_or_default(),
                version: step.expected_version,
            },
        })
    }

    pub(crate) fn discard_step_report(&self, step: &RunnerStep) {
        if self.abandoned.get() || !self.revalidate_chain() {
            self.abandoned.set(true);
            return;
        }
        let Some((stem, ordinal)) = step.source.destination() else {
            return;
        };
        remove_regular_file_if_present(&self.folder.join(format!("{stem}-{ordinal}.json")));
        if let Some(token) = self.token_for(ordinal) {
            remove_regular_file_if_present(
                &self
                    .folder
                    .join(format!("{RECEIPT_FILE_PREFIX}{token}.json")),
            );
        }
    }

    fn token_for(&self, ordinal: u32) -> Option<&str> {
        self.tokens
            .iter()
            .find(|(found, _)| *found == ordinal)
            .map(|(_, token)| token.as_str())
    }

    fn revalidate_chain(&self) -> bool {
        if !located_at_expected_path(&self.folder, &self.root, &self.rel) {
            return false;
        }
        let mut current = self.root.to_path_buf();
        for segment in self.rel.split('/') {
            current.push(segment);
            let Ok(meta) = std::fs::symlink_metadata(&current) else {
                return false;
            };
            if !meta.file_type().is_dir() || is_link_or_reparse(&meta) {
                return false;
            }
        }
        let Ok(actual) = std::fs::canonicalize(&self.folder) else {
            return false;
        };
        if actual != self.folder {
            return false;
        }
        matches!(
            report_folder_identity(&self.folder),
            Ok(identity) if identity == self.identity
        )
    }
}

impl Drop for ReportInvocation {
    fn drop(&mut self) {
        if self.abandoned.get() {
            return;
        }
        if !self.revalidate_chain() {
            self.abandoned.set(true);
            return;
        }
        for name in &self.written {
            remove_regular_file_if_present(&self.folder.join(name));
        }
        let _ = std::fs::remove_dir(&self.folder);
    }
}

fn single_argument_index(
    args: &[String],
    prefix: &str,
    display: &str,
    what: &str,
) -> Result<usize, String> {
    let mut found: Option<usize> = None;
    for (index, arg) in args.iter().enumerate() {
        if arg.starts_with(prefix) {
            if found.is_some() {
                return Err(format!(
                    "{display}'s test arguments have more than one {what} argument"
                ));
            }
            found = Some(index);
        }
    }
    found.ok_or_else(|| format!("{display}'s test arguments have no {what} argument"))
}

fn ensure_destination_absent(path: &Path, display_path: &str, display: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(format!(
            "{display}'s test report destination {display_path} already exists"
        )),
    }
}

fn remove_regular_file_if_present(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_file() && !is_link_or_reparse(&meta) {
        let _ = std::fs::remove_file(path);
    }
}

fn read_bounded(path: &Path, limit: u64, expected_final: &Path) -> FileRead {
    let file = match credentials::open_no_follow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return match std::fs::symlink_metadata(path) {
                Ok(_) => FileRead::Unreadable,
                Err(_) => FileRead::Missing,
            };
        }
        Err(_) => return FileRead::Unreadable,
    };
    if credentials::handle_is_regular_file(&file).is_err() {
        return FileRead::Unreadable;
    }
    let Ok(meta) = file.metadata() else {
        return FileRead::Unreadable;
    };
    if meta.len() > limit {
        return FileRead::Unreadable;
    }
    match credentials::handle_final_path(&file) {
        Some(Some(actual)) => {
            if actual != expected_final {
                return FileRead::Unreadable;
            }
        }
        Some(None) => {}
        None => return FileRead::Unreadable,
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(limit + 1);
    if limited.read_to_end(&mut bytes).is_err() {
        return FileRead::Unreadable;
    }
    if bytes.len() as u64 > limit {
        return FileRead::Unreadable;
    }
    FileRead::Bytes(bytes)
}

fn located_at_expected_path(actual: &Path, root: &Path, rel: &str) -> bool {
    let mut expected = root.to_path_buf();
    for segment in rel.split('/').filter(|segment| !segment.is_empty()) {
        expected.push(segment);
    }
    let mut expected_components = expected.components();
    for actual_component in actual.components() {
        let Some(expected_component) = expected_components.next() else {
            return false;
        };
        if !same_path_component(actual_component, expected_component) {
            return false;
        }
    }
    expected_components.next().is_none()
}

#[cfg(windows)]
fn same_os_str_ignore_ascii_case(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    left.as_encoded_bytes()
        .eq_ignore_ascii_case(right.as_encoded_bytes())
}

fn same_path_component(left: Component<'_>, right: Component<'_>) -> bool {
    #[cfg(windows)]
    {
        match (left, right) {
            (Component::Prefix(left), Component::Prefix(right)) => {
                same_os_str_ignore_ascii_case(left.as_os_str(), right.as_os_str())
            }
            (Component::RootDir, Component::RootDir) => true,
            (Component::CurDir, Component::CurDir) => true,
            (Component::ParentDir, Component::ParentDir) => true,
            (Component::Normal(left), Component::Normal(right)) => {
                same_os_str_ignore_ascii_case(left, right)
            }
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn verify_created_folder(folder: &Path, canonical_root: &Path, rel: &str) -> Result<(), String> {
    let actual = match std::fs::canonicalize(folder) {
        Ok(path) => path,
        Err(error) => {
            return Err(format!(
                "the test report folder {} could not be resolved: {error}",
                folder.display()
            ));
        }
    };
    if !located_at_expected_path(&actual, canonical_root, rel) {
        return Err(format!(
            "the test report folder {} is not where this run created it",
            folder.display()
        ));
    }
    let meta = match std::fs::symlink_metadata(folder) {
        Ok(meta) => meta,
        Err(error) => {
            return Err(format!(
                "the test report folder {} could not be inspected: {error}",
                folder.display()
            ));
        }
    };
    if !meta.file_type().is_dir() || is_link_or_reparse(&meta) {
        return Err(format!(
            "the test report folder {} is not a plain directory",
            folder.display()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn report_folder_identity(path: &Path) -> Result<DirIdentity, String> {
    use std::io;
    use std::mem::{MaybeUninit, size_of};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| error.to_string())?;
    let meta = file.metadata().map_err(|error| error.to_string())?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("not a plain directory".to_string());
    }
    let mut id = MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: file owns the live handle and id is writable for the exact ABI size.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            id.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if status == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    // SAFETY: a successful FileIdInfo query initialized the structure.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let id = unsafe { id.assume_init() };
    Ok(DirIdentity {
        volume: id.VolumeSerialNumber,
        file: u128::from_le_bytes(id.FileId.Identifier),
    })
}

#[cfg(unix)]
fn report_folder_identity(path: &Path) -> Result<DirIdentity, String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
        .open(path)
        .map_err(|error| error.to_string())?;
    let meta = file.metadata().map_err(|error| error.to_string())?;
    if !meta.file_type().is_dir() {
        return Err("not a directory".to_string());
    }
    Ok(DirIdentity {
        volume: meta.dev(),
        file: u128::from(meta.ino()),
    })
}

#[cfg(not(any(windows, unix)))]
fn report_folder_identity(_path: &Path) -> Result<DirIdentity, String> {
    Err("report folder identity is unsupported on this platform".to_string())
}

#[cfg(windows)]
fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_type().is_symlink()
        || meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
}

#[cfg(not(windows))]
fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// The runner step behind one command of an automatic fast plan. Such a plan
/// holds only two kinds of `node` command: `node --test` with its files, and a
/// planned runner command. Any other `node` command is refused, so nobody has to
/// guess what it would start. Other programs are not looked at.
fn recognise_command(executable: &str, args: &[String]) -> RunnerRecognition {
    let is_node = Path::new(executable)
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("node"));
    if !is_node || args.first().is_some_and(|first| first == "--test") {
        return RunnerRecognition::Unrelated;
    }
    match recognise(args) {
        RunnerRecognition::Unrelated => {
            RunnerRecognition::Malformed("not a planned node command".to_string())
        }
        answer => answer,
    }
}

/// Each item is a command as shown, its program and its arguments.
pub(crate) fn preflight_runner_steps(
    items: &[(&str, &str, &[String])],
) -> Result<Vec<Option<RunnerStep>>, String> {
    let mut result: Vec<Option<RunnerStep>> = Vec::with_capacity(items.len());
    let mut seen: Vec<((&'static str, u32), &str)> = Vec::new();
    for &(display, executable, args) in items {
        let step = match recognise_command(executable, args) {
            RunnerRecognition::Unrelated => None,
            RunnerRecognition::Malformed(reason) => {
                return Err(format!(
                    "refusing to start a malformed test-runner step ({reason}): {display}"
                ));
            }
            RunnerRecognition::Runner(step) => Some(step),
        };
        if let Some(step) = &step
            && let Some(destination) = step.source.destination()
        {
            if seen.iter().any(|(existing, _)| *existing == destination) {
                return Err(format!(
                    "refusing to start: two steps would write the same test report ({}-{}): {display}",
                    destination.0, destination.1
                ));
            }
            seen.push((destination, display));
        }
        result.push(step);
    }
    Ok(result)
}

// ---- layer 3: parsing ----------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParseFault {
    NoReceipt,
    BadReceipt,
    WrongRelease(String),
    SavedResults { configured: bool, state: bool },
    TypeChecking,
    FileModuleCache,
    ReportMissing,
    Unreadable,
    FailedSuites(u64),
    NotSuccessful,
    Inconsistent,
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TestCounts {
    pub(crate) passed: u64,
    pub(crate) failed: u64,
    pub(crate) pending: u64,
    pub(crate) todo: u64,
}

impl TestCounts {
    pub(crate) fn executed(&self) -> u64 {
        self.passed.saturating_add(self.failed)
    }

    fn total(&self) -> u64 {
        self.executed()
            .saturating_add(self.pending)
            .saturating_add(self.todo)
    }
}

type JsonObject = serde_json::Map<String, serde_json::Value>;

struct UniqueKeys(serde_json::Value);

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer
            .deserialize_any(UniqueKeysVisitor)
            .map(UniqueKeys)
    }
}

struct UniqueKeysVisitor;

impl<'de> Visitor<'de> for UniqueKeysVisitor {
    type Value = serde_json::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value without repeated object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(serde_json::Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(serde_json::Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(serde_json::Value::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        serde_json::Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or_else(|| E::custom("non-finite JSON number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(serde_json::Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(serde_json::Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(serde_json::Value::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(serde_json::Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        UniqueKeys::deserialize(deserializer).map(|wrapper| wrapper.0)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(UniqueKeys(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(serde_json::Value::Array(values))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(de::Error::custom(format!(
                    "repeated key {key:?} in JSON object"
                )));
            }
            let UniqueKeys(value) = map.next_value()?;
            object.insert(key, value);
        }
        Ok(serde_json::Value::Object(object))
    }
}

pub(crate) fn counts_from_object(
    object: &JsonObject,
    keys: [&str; 4],
) -> Result<TestCounts, ParseFault> {
    let mut numbers = [0u64; 4];
    for (index, key) in keys.iter().enumerate() {
        let number = object
            .get(*key)
            .and_then(serde_json::Value::as_u64)
            .ok_or(ParseFault::Unreadable)?;
        numbers[index] = number;
    }
    let counts = TestCounts {
        passed: numbers[0],
        failed: numbers[1],
        pending: numbers[2],
        todo: numbers[3],
    };
    let results = object
        .get("testResults")
        .and_then(serde_json::Value::as_array)
        .ok_or(ParseFault::Unreadable)?;
    let total = counts.total();
    if total > 0 && results.is_empty() {
        return Err(ParseFault::Unreadable);
    }
    if total > 0 {
        for entry in results {
            let entry_object = entry.as_object().ok_or(ParseFault::Unreadable)?;
            if !entry_object
                .get("assertionResults")
                .is_some_and(serde_json::Value::is_array)
            {
                return Err(ParseFault::Unreadable);
            }
        }
    }
    Ok(counts)
}

/// Vitest's own verdict must agree with its exit code. A file that fails to
/// load, or a failing `beforeAll`, is a failed suite with no failed test. The
/// report must also agree with itself: its totals, its counts and its lists of
/// files and tests. A test that never got a result is counted only in the
/// total, so a report with one is refused.
fn vitest_counts(bytes: &[u8]) -> Result<TestCounts, ParseFault> {
    let UniqueKeys(value) =
        serde_json::from_slice::<UniqueKeys>(bytes).map_err(|_| ParseFault::Unreadable)?;
    let object = value.as_object().ok_or(ParseFault::Unreadable)?;
    let counts = counts_from_object(
        object,
        [
            "numPassedTests",
            "numFailedTests",
            "numPendingTests",
            "numTodoTests",
        ],
    )?;
    let number = |key: &str| {
        object
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .ok_or(ParseFault::Unreadable)
    };
    let passed_suites = number("numPassedTestSuites")?;
    let failed_suites = number("numFailedTestSuites")?;
    let pending_suites = number("numPendingTestSuites")?;
    let listed_suites = passed_suites
        .checked_add(failed_suites)
        .and_then(|sum| sum.checked_add(pending_suites));
    let suites = number("numTotalTestSuites")?;
    // Vitest counts every test file as a suite, and each `describe` in it.
    let files = array_of(object.get("testResults")).len() as u64;
    let success = object
        .get("success")
        .and_then(serde_json::Value::as_bool)
        .ok_or(ParseFault::Unreadable)?;
    let total = number("numTotalTests")?;
    // `judge` words failed tests and a run without tests; Vitest also writes
    // `success: false` when it found no test file.
    if counts.failed == 0 {
        if failed_suites > 0 {
            return Err(ParseFault::FailedSuites(failed_suites));
        }
        if !success && counts.executed() > 0 {
            return Err(ParseFault::NotSuccessful);
        }
        if total != counts.total()
            || listed_suites != Some(suites)
            || suites < files
            || (counts.passed > 0 && passed_suites == 0)
            || listed_counts(object, false)? != Some(counts)
        {
            return Err(ParseFault::Inconsistent);
        }
    }
    Ok(counts)
}

fn array_of(value: Option<&serde_json::Value>) -> &[serde_json::Value] {
    value
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// Jest's report at exit code 0. A suite is one test file. The totals can be
/// rewritten by a project's `testResultsProcessor`, so the list of files and
/// tests must agree with them.
fn jest_counts(bytes: &[u8]) -> Result<TestCounts, ParseFault> {
    let UniqueKeys(value) =
        serde_json::from_slice::<UniqueKeys>(bytes).map_err(|_| ParseFault::Unreadable)?;
    let object = value.as_object().ok_or(ParseFault::Unreadable)?;
    let counts = counts_from_object(
        object,
        [
            "numPassedTests",
            "numFailedTests",
            "numPendingTests",
            "numTodoTests",
        ],
    )?;
    let number = |key: &str| {
        object
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .ok_or(ParseFault::Unreadable)
    };
    let flag = |key: &str| {
        object
            .get(key)
            .and_then(serde_json::Value::as_bool)
            .ok_or(ParseFault::Unreadable)
    };
    let passed_suites = number("numPassedTestSuites")?;
    let failed_suites = number("numFailedTestSuites")?;
    let pending_suites = number("numPendingTestSuites")?;
    let listed_suites = passed_suites
        .checked_add(failed_suites)
        .and_then(|sum| sum.checked_add(pending_suites));
    let suites = number("numTotalTestSuites")?;
    let broken_suites = number("numRuntimeErrorTestSuites")?;
    let total = number("numTotalTests")?;
    let success = flag("success")?;
    let interrupted = flag("wasInterrupted")?;
    // `judge` words failed tests.
    if counts.failed > 0 {
        return Ok(counts);
    }
    let files = array_of(object.get("testResults"));
    let failed_files = files
        .iter()
        .filter(|file| file.get("status").and_then(serde_json::Value::as_str) == Some("failed"))
        .count() as u64;
    let failed = failed_files.max(failed_suites).max(broken_suites);
    if failed > 0 {
        return Err(ParseFault::FailedSuites(failed));
    }
    if !success || interrupted {
        return Err(ParseFault::NotSuccessful);
    }
    if total != counts.total()
        || listed_suites != Some(suites)
        || suites != files.len() as u64
        || (counts.passed > 0 && passed_suites == 0)
        || listed_counts(object, true)? != Some(counts)
    {
        return Err(ParseFault::Inconsistent);
    }
    Ok(counts)
}

fn jest_parse(evidence: &RunnerEvidence<'_>) -> Result<TestCounts, ParseFault> {
    match evidence {
        RunnerEvidence::ReportJson { report, .. } => match report {
            FileRead::Missing => Err(ParseFault::ReportMissing),
            FileRead::Unreadable => Err(ParseFault::Unreadable),
            FileRead::Bytes(bytes) => jest_counts(bytes),
        },
        RunnerEvidence::Stdout(_) => Err(ParseFault::Unreadable),
    }
}

/// Counts the tests in `testResults`. Without `any_status`, `None` when a file
/// did not pass; Jest 29 and later also write `focused` for a file with skipped
/// tests.
fn listed_counts(object: &JsonObject, any_status: bool) -> Result<Option<TestCounts>, ParseFault> {
    let mut counts = TestCounts {
        passed: 0,
        failed: 0,
        pending: 0,
        todo: 0,
    };
    for file in array_of(object.get("testResults")) {
        if !any_status && file.get("status").and_then(serde_json::Value::as_str) != Some("passed") {
            return Ok(None);
        }
        for test in array_of(file.get("assertionResults")) {
            match test.get("status").and_then(serde_json::Value::as_str) {
                Some("passed") => counts.passed += 1,
                Some("failed") => counts.failed += 1,
                Some("todo") => counts.todo += 1,
                Some("skipped" | "pending") => counts.pending += 1,
                Some("disabled") if any_status => counts.pending += 1,
                _ => return Err(ParseFault::Unreadable),
            }
        }
    }
    Ok(Some(counts))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct VitestReceipt {
    schema: u64,
    token: String,
    version: String,
    configured_replay: bool,
    state_replay: bool,
    typecheck: bool,
    fs_module_cache: bool,
}

fn vitest_receipt_check(bytes: &[u8], expect: &ReceiptExpectation) -> Result<(), ParseFault> {
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return Err(ParseFault::BadReceipt);
    }
    let first = bytes
        .iter()
        .copied()
        .find(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'));
    if first != Some(b'{') {
        return Err(ParseFault::BadReceipt);
    }
    let receipt: VitestReceipt =
        serde_json::from_slice(bytes).map_err(|_| ParseFault::BadReceipt)?;
    if receipt.schema != 1 || receipt.token != expect.token {
        return Err(ParseFault::BadReceipt);
    }
    if receipt.version != expect.version {
        let actual = if parse_version(&receipt.version).is_some() {
            receipt.version
        } else {
            "<unrecognised>".to_string()
        };
        return Err(ParseFault::WrongRelease(actual));
    }
    if receipt.configured_replay || receipt.state_replay {
        return Err(ParseFault::SavedResults {
            configured: receipt.configured_replay,
            state: receipt.state_replay,
        });
    }
    if receipt.typecheck {
        return Err(ParseFault::TypeChecking);
    }
    if receipt.fs_module_cache {
        return Err(ParseFault::FileModuleCache);
    }
    Ok(())
}

fn vitest_parse(evidence: &RunnerEvidence<'_>) -> Result<TestCounts, ParseFault> {
    match evidence {
        RunnerEvidence::ReportJson {
            report,
            receipt,
            expect,
        } => {
            let report: &FileRead = report;
            let receipt: &FileRead = receipt;
            let expect: &ReceiptExpectation = expect;
            match receipt {
                FileRead::Missing => return Err(ParseFault::NoReceipt),
                FileRead::Unreadable => return Err(ParseFault::BadReceipt),
                FileRead::Bytes(bytes) => vitest_receipt_check(bytes, expect)?,
            }
            match report {
                FileRead::Missing => Err(ParseFault::ReportMissing),
                FileRead::Unreadable => Err(ParseFault::Unreadable),
                FileRead::Bytes(bytes) => vitest_counts(bytes),
            }
        }
        RunnerEvidence::Stdout(_) => Err(ParseFault::Unreadable),
    }
}

fn mocha_parse(evidence: &RunnerEvidence<'_>) -> Result<TestCounts, ParseFault> {
    match evidence {
        RunnerEvidence::Stdout(text) => mocha_counts(text),
        RunnerEvidence::ReportJson { .. } => Err(ParseFault::Unreadable),
    }
}

/// Removes `ESC [ digits and semicolons m`. Any other escape stays, so a line
/// that holds one is no summary line.
fn without_colours(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("\u{1b}[") {
        let (before, sequence) = rest.split_at(start);
        plain.push_str(before);
        let body = &sequence[2..];
        let end = body
            .find(|ch: char| !(ch.is_ascii_digit() || ch == ';'))
            .unwrap_or(body.len());
        if body[end..].starts_with('m') {
            rest = &body[end + 1..];
        } else {
            plain.push_str(&sequence[..2]);
            rest = body;
        }
    }
    plain.push_str(rest);
    plain
}

/// The order in which Mocha prints its counts.
const MOCHA_COUNT_WORDS: [&str; 3] = ["passing", "pending", "failing"];

/// `3ms`, `2s`, `1m`, `1h` or `1d`.
fn is_mocha_duration(text: &str) -> bool {
    ["ms", "s", "m", "h", "d"].iter().any(|unit| {
        text.strip_suffix(*unit).is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
    })
}

/// The place in `MOCHA_COUNT_WORDS` when the whole line reads like a count, such
/// as `3 pending` or `1 passing (3ms)`. It may still be malformed. A line with
/// anything more, as in `3 pending, 7 paid`, is something a test printed; only
/// the passing line has a duration.
fn mocha_count_line(line: &str) -> Option<usize> {
    let line = line.trim();
    let after = line.trim_start_matches(|ch: char| ch.is_ascii_digit());
    if after.len() == line.len() {
        return None;
    }
    let after = after.strip_prefix(' ')?;
    let has_duration = |tail: &str| {
        tail.strip_prefix(" (")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(is_mocha_duration)
    };
    MOCHA_COUNT_WORDS
        .iter()
        .enumerate()
        .position(|(place, word)| {
            after
                .strip_prefix(*word)
                .is_some_and(|tail| tail.is_empty() || (place == 0 && has_duration(tail)))
        })
}

/// A line that stands where the summary goes on and starts like a count: two
/// blanks, a number, and one of the words, whole or cut off. Mocha leaves the
/// line below its summary empty, so this is a damaged count and not other output.
fn is_damaged_mocha_count(line: &str) -> bool {
    let Some(line) = line.strip_prefix("  ") else {
        return false;
    };
    let after = line.trim_start_matches(|ch: char| ch.is_ascii_digit());
    if after.len() == line.len() {
        return false;
    }
    let after = after.trim_start();
    if after.is_empty() {
        return true;
    }
    let end = after
        .find(|ch: char| !ch.is_alphabetic())
        .unwrap_or(after.len());
    let text = &after[..end];
    !text.is_empty()
        && MOCHA_COUNT_WORDS
            .iter()
            .any(|word| word.starts_with(text) || text.starts_with(*word))
}

/// `line` without its escape sequences.
fn without_escapes(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            plain.push(ch);
        } else if chars.next_if_eq(&'[').is_some() {
            // Parameters, then one final character from `@` to `~`.
            while chars.next_if(|ch| (' '..='?').contains(ch)).is_some() {}
            let _ = chars.next_if(|ch| ('@'..='~').contains(ch));
        }
    }
    plain
}

/// The number of one well-formed summary line.
fn mocha_count(line: &str, word: usize) -> Option<u64> {
    let (number, tail) = line.strip_prefix("  ")?.split_once(' ')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !is_number(number) || (number.len() > 1 && number.starts_with('0')) {
        return None;
    }
    let tail = tail.strip_prefix(MOCHA_COUNT_WORDS[word])?;
    let complete = if word == 0 {
        is_mocha_duration(tail.strip_prefix(" (")?.strip_suffix(')')?)
    } else {
        tail.is_empty()
    };
    if complete { number.parse().ok() } else { None }
}

/// Mocha's summary is one passing line, then at most one pending and one
/// failing line, each directly below the one before. A test can print anything,
/// so one more line that is a whole count makes the summary ambiguous. A
/// sentence such as `3 pending invoices` does not, unless it stands where the
/// summary would go on.
fn mocha_counts(stdout: &str) -> Result<TestCounts, ParseFault> {
    let plain = without_colours(&stdout.replace("\r\n", "\n"));
    // Mocha clears the screen before the tests; a count above that is not its own.
    if let Some((_, own)) = plain.split_once(MOCHA_CLEAR_SCREEN)
        && !own.lines().any(|line| mocha_count_line(line) == Some(0))
    {
        return Err(ParseFault::Unreadable);
    }
    let text = plain.replace(MOCHA_CLEAR_SCREEN, "\n");
    let mut lines: Vec<(usize, usize, &str)> = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        if let Some(word) = mocha_count_line(line) {
            lines.push((index, word, line));
            continue;
        }
        // A count that an unknown escape sequence hides must not vanish.
        if line.contains('\u{1b}') && mocha_count_line(&without_escapes(line)).is_some() {
            return Err(ParseFault::Unreadable);
        }
        let below_a_count = lines
            .last()
            .is_some_and(|(previous, _, _)| previous + 1 == index);
        if below_a_count && is_damaged_mocha_count(line) {
            return Err(ParseFault::Unreadable);
        }
    }
    let passing = lines.iter().filter(|(_, word, _)| *word == 0).count();
    if passing == 0 {
        return Err(ParseFault::Unreadable);
    }
    let in_order = lines
        .windows(2)
        .all(|pair| pair[1].0 == pair[0].0 + 1 && pair[1].1 > pair[0].1);
    if passing > 1 || lines[0].1 != 0 || !in_order {
        return Err(ParseFault::Ambiguous);
    }
    let mut counts = [0u64; 3];
    for (_, word, line) in lines {
        counts[word] = mocha_count(line, word).ok_or(ParseFault::Unreadable)?;
    }
    Ok(TestCounts {
        passed: counts[0],
        failed: counts[2],
        pending: counts[1],
        todo: 0,
    })
}

// ---- layer 4: judgment and wording (common) ------------------------------

pub(crate) const VERIFY_STEP_NO_TESTS_EXIT_CODE: i32 = 125;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StepObservation {
    pub(crate) counts: TestCounts,
}

impl StepObservation {
    pub(crate) fn clause(&self) -> String {
        clause_for(self.counts.executed())
    }
}

pub(crate) fn judge(display: &str, counts: TestCounts) -> Result<StepObservation, String> {
    if counts.failed > 0 {
        return Err(format!(
            "{display}'s test report lists {} failed test(s) although {display} exited 0",
            counts.failed
        ));
    }
    if counts.executed() == 0 {
        return Err(format!(
            "{display} ran no tests for this step (report: {} passed, {} failed, {} skipped, {} todo)",
            counts.passed, counts.failed, counts.pending, counts.todo
        ));
    }
    Ok(StepObservation { counts })
}

fn stop_step(result: &mut ExecutionResult, reason: &str) {
    result.exit_code = VERIFY_STEP_NO_TESTS_EXIT_CODE;
    let old_stderr = std::mem::take(&mut result.stderr);
    result.stderr =
        format!("Could not verify: {reason}. The step cannot be counted as a pass.\n{old_stderr}");
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn reason_for_fault(step: &RunnerStep, invocation: &ReportInvocation, fault: ParseFault) -> String {
    let display = step.kind.display;
    match step.source {
        EvidenceSource::ReportFile { stem, ordinal } => {
            let report_path = format!("{}/{stem}-{ordinal}.json", invocation.rel);
            let token = invocation.token_for(ordinal).unwrap_or("");
            let receipt_path = format!("{}/{RECEIPT_FILE_PREFIX}{token}.json", invocation.rel);
            match fault {
                ParseFault::NoReceipt => format!(
                    "{display} left no Ledgerful run receipt at {receipt_path}, so this run cannot be tied to this step"
                ),
                ParseFault::BadReceipt => format!(
                    "the Ledgerful run receipt at {receipt_path} could not be read or does not belong to this step"
                ),
                ParseFault::WrongRelease(actual) => format!(
                    "the run receipt names {display} release {actual}, not the planned {}",
                    step.expected_version
                ),
                ParseFault::SavedResults { configured, state } => format!(
                    "{display} replayed saved results instead of running tests (requested by the configuration: {}; saved results loaded: {}), so no test is counted as run",
                    yes_no(configured),
                    yes_no(state)
                ),
                ParseFault::TypeChecking => format!(
                    "the project turns on {display} type checking, which fast scope does not support, so the test count cannot be trusted"
                ),
                ParseFault::FileModuleCache => format!(
                    "the project turns on the {display} file-module cache, which fast scope does not support, so a result may come from saved modules"
                ),
                ParseFault::ReportMissing => {
                    format!("{display} wrote no test report at {report_path}")
                }
                ParseFault::Unreadable => {
                    format!("{display}'s test report at {report_path} could not be read")
                }
                ParseFault::FailedSuites(count) => format!(
                    "{display}'s test report lists {count} failed test file(s) or suite(s) although {display} exited 0"
                ),
                ParseFault::NotSuccessful => format!(
                    "{display}'s test report says the run did not succeed although {display} exited 0"
                ),
                ParseFault::Inconsistent => format!(
                    "{display}'s test report contradicts itself: its totals, counts and lists of files and tests differ"
                ),
                ParseFault::Ambiguous => format!("{display}'s test summary is ambiguous"),
            }
        }
        EvidenceSource::CapturedStdout => match fault {
            ParseFault::Ambiguous => format!("{display}'s test summary is ambiguous"),
            _ => format!("{display}'s test summary could not be read"),
        },
    }
}

pub(crate) fn finish_step(
    step: &RunnerStep,
    invocation: &ReportInvocation,
    result: &mut ExecutionResult,
) -> Option<StepObservation> {
    if result.exit_code != 0 {
        invocation.discard_step_report(step);
        return None;
    }
    let owned = match invocation.acquire(step, result) {
        Ok(evidence) => evidence,
        Err(reason) => {
            stop_step(result, &reason);
            return None;
        }
    };
    let counts = match (step.kind.parse)(&owned.as_evidence()) {
        Ok(counts) => counts,
        Err(fault) => {
            let reason = reason_for_fault(step, invocation, fault);
            stop_step(result, &reason);
            return None;
        }
    };
    match judge(step.kind.display, counts) {
        Ok(observation) => Some(observation),
        Err(reason) => {
            stop_step(result, &reason);
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TestsRan {
    executed: u64,
}

pub(crate) fn tests_ran(
    observations: &[Option<StepObservation>],
    result_count: usize,
) -> Option<TestsRan> {
    if result_count == 0 || observations.len() != result_count {
        return None;
    }
    let mut executed: u64 = 0;
    for observation in observations {
        let observed = observation.as_ref()?;
        executed = executed.saturating_add(observed.counts.executed());
    }
    Some(TestsRan { executed })
}

impl TestsRan {
    pub(crate) fn clause(&self) -> String {
        clause_for(self.executed)
    }
}

fn clause_for(executed: u64) -> String {
    let phrase = if executed == 1 {
        "1 test".to_string()
    } else {
        format!("{executed} tests")
    };
    format!("{phrase} ran, as the runner reported; a quick check can miss affected tests.")
}

pub(crate) fn reconcile_assurance_line(line: String, tests: Option<&TestsRan>) -> String {
    let Some(tests) = tests else {
        return line;
    };
    let phrase = "test-case count unavailable";
    let Some(index) = line.find(phrase) else {
        return line;
    };
    let replacement = format!(
        "test cases executed: {}, from the runner's report",
        tests.executed
    );
    let mut replaced = String::with_capacity(line.len() + replacement.len());
    replaced.push_str(&line[..index]);
    replaced.push_str(&replacement);
    replaced.push_str(&line[index + phrase.len()..]);
    replaced
}

// ---- the project gate: installed release, launch folder and settings files ----

pub(crate) fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.');
    let major = parse_version_component(parts.next()?)?;
    let minor = parse_version_component(parts.next()?)?;
    let patch = parse_version_component(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_version_component(part: &str) -> Option<u64> {
    if part.is_empty() || part.len() > 9 {
        return None;
    }
    if !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u64>().ok()
}

fn supported_versions_text() -> String {
    let mut versions: Vec<&'static str> = VITEST_RELEASES
        .iter()
        .map(|release| release.version)
        .collect();
    versions.sort_unstable();
    versions.join(", ")
}

fn vitest_not_installed_text() -> String {
    "Vitest is not installed in node_modules at the repository root (node_modules/vitest/package.json must name vitest and give a version written MAJOR.MINOR.PATCH such as 5.1.2, and node_modules/vitest/vitest.mjs must exist), so fast scope cannot start it (install the project's dependencies)".to_string()
}

fn vitest_outside_repository_text() -> String {
    "the installed Vitest (node_modules/vitest) resolves to a place outside the repository, which fast scope does not start".to_string()
}

/// How one runner is installed, and the refusals that name it.
struct RunnerInstall {
    package: &'static str,
    entry: &'static [&'static str],
    not_installed: fn() -> String,
    outside: fn() -> String,
}

static VITEST_INSTALL: RunnerInstall = RunnerInstall {
    package: "vitest",
    entry: &["vitest.mjs"],
    not_installed: vitest_not_installed_text,
    outside: vitest_outside_repository_text,
};

static MOCHA_INSTALL: RunnerInstall = RunnerInstall {
    package: "mocha",
    entry: &["bin", "mocha.js"],
    not_installed: mocha_not_installed_text,
    outside: mocha_outside_repository_text,
};

static JEST_INSTALL: RunnerInstall = RunnerInstall {
    package: "jest",
    entry: &["bin", "jest.js"],
    not_installed: jest_not_installed_text,
    outside: jest_outside_repository_text,
};

/// The version text and its three numbers, of a runner installed inside the
/// repository.
fn read_install(root: &Path, install: &RunnerInstall) -> Result<(String, (u64, u64, u64)), String> {
    // One path form on both sides: `dunce` keeps the long form only for long
    // paths, so a deep package store would look like another place.
    let root_canonical = match std::fs::canonicalize(root) {
        Ok(path) => path,
        Err(_) => return Err((install.not_installed)()),
    };
    let install_folder = root.join("node_modules").join(install.package);
    let meta = match std::fs::metadata(&install_folder) {
        Ok(meta) => meta,
        Err(_) => return Err((install.not_installed)()),
    };
    if !meta.is_dir() {
        return Err((install.not_installed)());
    }
    let canonical_folder = match std::fs::canonicalize(&install_folder) {
        Ok(path) => path,
        Err(_) => return Err((install.not_installed)()),
    };
    if !canonical_folder.starts_with(&root_canonical) {
        return Err((install.outside)());
    }
    let package_path = canonical_folder.join("package.json");
    let package_canonical = match std::fs::canonicalize(&package_path) {
        Ok(path) => path,
        Err(_) => return Err((install.not_installed)()),
    };
    if !package_canonical.starts_with(&root_canonical) {
        return Err((install.outside)());
    }
    let package_meta = match std::fs::metadata(&package_path) {
        Ok(meta) => meta,
        Err(_) => return Err((install.not_installed)()),
    };
    if !package_meta.is_file() || package_meta.len() > MAX_PACKAGE_BYTES {
        return Err((install.not_installed)());
    }
    let mut package_bytes = Vec::new();
    let package_file = match std::fs::File::open(&package_path) {
        Ok(file) => file,
        Err(_) => return Err((install.not_installed)()),
    };
    let mut limited = package_file.take(MAX_PACKAGE_BYTES + 1);
    if limited.read_to_end(&mut package_bytes).is_err()
        || package_bytes.len() as u64 > MAX_PACKAGE_BYTES
    {
        return Err((install.not_installed)());
    }
    let package_text = match String::from_utf8(package_bytes) {
        Ok(text) => text,
        Err(_) => return Err((install.not_installed)()),
    };
    let package_value: serde_json::Value = match serde_json::from_str(&package_text) {
        Ok(value) => value,
        Err(_) => return Err((install.not_installed)()),
    };
    let Some(package_object) = package_value.as_object() else {
        return Err((install.not_installed)());
    };
    if package_object
        .get("name")
        .and_then(serde_json::Value::as_str)
        != Some(install.package)
    {
        return Err((install.not_installed)());
    }
    let Some(version) = package_object
        .get("version")
        .and_then(serde_json::Value::as_str)
    else {
        return Err((install.not_installed)());
    };
    let mut entry_path = canonical_folder.clone();
    entry_path.extend(install.entry);
    let entry_canonical = match std::fs::canonicalize(&entry_path) {
        Ok(path) => path,
        Err(_) => return Err((install.not_installed)()),
    };
    if !entry_canonical.starts_with(&root_canonical) {
        return Err((install.outside)());
    }
    let entry_meta = match std::fs::metadata(&entry_path) {
        Ok(meta) => meta,
        Err(_) => return Err((install.not_installed)()),
    };
    if !entry_meta.is_file() {
        return Err((install.not_installed)());
    }
    match parse_version(version) {
        Some(numbers) => Ok((version.to_string(), numbers)),
        None => Err((install.not_installed)()),
    }
}

pub(crate) fn read_vitest_install(root: &Path) -> Result<&'static VitestRelease, String> {
    let (version, _) = read_install(root, &VITEST_INSTALL)?;
    VITEST_RELEASES
        .iter()
        .find(|release| release.version == version)
        .ok_or_else(|| {
            format!(
                "the installed Vitest is {version}; fast scope plans only these Vitest releases: {}",
                supported_versions_text()
            )
        })
}

fn mocha_not_installed_text() -> String {
    "Mocha is not installed in node_modules at the repository root (node_modules/mocha/package.json must name mocha and give a version written MAJOR.MINOR.PATCH, and node_modules/mocha/bin/mocha.js must exist), so fast scope cannot start it (install the project's dependencies)".to_string()
}

fn mocha_outside_repository_text() -> String {
    "the installed Mocha (node_modules/mocha) resolves to a place outside the repository, which fast scope does not start".to_string()
}

fn read_mocha_install(root: &Path) -> Result<(), String> {
    let (version, numbers) = read_install(root, &MOCHA_INSTALL)?;
    if (MOCHA_MIN..=MOCHA_MAX).contains(&numbers) {
        Ok(())
    } else {
        Err(format!(
            "the installed Mocha is version {version}; fast scope plans Mocha 11.0.0 to 12.0.3 only (four releases were tried, and other releases have not been checked)"
        ))
    }
}

fn jest_not_installed_text() -> String {
    "Jest is not installed in node_modules at the repository root (node_modules/jest/package.json must name jest and give a version written MAJOR.MINOR.PATCH, and node_modules/jest/bin/jest.js must exist), so fast scope cannot start it (install the project's dependencies)".to_string()
}

fn jest_outside_repository_text() -> String {
    "the installed Jest (node_modules/jest) resolves to a place outside the repository, which fast scope does not start".to_string()
}

/// The canonical root of a project whose Jest may be started from `launch`.
pub(crate) fn jest_project_gate(root: &Path, launch: &Path) -> Result<PathBuf, String> {
    let root = dunce::canonicalize(root).map_err(|_| jest_not_installed_text())?;
    if let Some(text) = launch_folder_text(JEST.display, &root, launch) {
        return Err(text);
    }
    let (version, numbers) = read_install(&root, &JEST_INSTALL)?;
    if !(JEST_MIN..=JEST_MAX).contains(&numbers) {
        return Err(format!(
            "the installed Jest is version {version}; fast scope plans Jest 28.0.0 to 30.5.2 only (five releases were tried, and other releases have not been checked)"
        ));
    }
    read_root_manifest(&root, "jest")?;
    Ok(root)
}

/// The root `package.json`, when its `test` script is still `script` and npm
/// would still run nothing around it.
fn read_root_manifest(root: &Path, script: &str) -> Result<JsonObject, String> {
    let path = root.join("package.json");
    let mut bytes = Vec::new();
    let object = std::fs::symlink_metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .and_then(|_| std::fs::File::open(&path).ok())
        .and_then(|file| {
            file.take(MAX_PACKAGE_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()
        })
        .filter(|_| bytes.len() as u64 <= MAX_PACKAGE_BYTES)
        .and_then(|_| serde_json::from_slice::<JsonObject>(&bytes).ok())
        .ok_or_else(|| {
            "package.json could not be read as a JSON object of at most 1 MiB, so fast scope cannot tell which test files cover a change".to_string()
        })?;
    let scripts = object.get("scripts").and_then(serde_json::Value::as_object);
    let test = scripts
        .and_then(|map| map.get("test"))
        .and_then(serde_json::Value::as_str);
    if test.map(str::trim) != Some(script) {
        return Err(format!(
            "the `test` script of package.json is not exactly `{script}`"
        ));
    }
    if scripts.is_some_and(|map| map.contains_key("pretest") || map.contains_key("posttest")) {
        return Err(format!(
            "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `{script}` run would skip"
        ));
    }
    Ok(object)
}

fn entry_exists(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Mocha takes the nearest settings file from its folder upwards, without
/// stopping at the repository, so every parent folder counts. `root` is
/// canonical. A folder reached through a Windows junction has other parents
/// than the real one, and Mocha may see either, so both are checked.
fn scan_mocha_settings(
    root: &Path,
    launch: &Path,
    has_key: bool,
    exists: &dyn Fn(&Path) -> std::io::Result<bool>,
) -> Result<(), String> {
    let mut found: Vec<String> = Vec::new();
    let mut unknown: Option<String> = None;
    let chains = settings_search_chains(root, launch, true);
    let folders = chains.iter().flat_map(|chain| chain.iter().enumerate());
    'folders: for (depth, dir) in folders {
        if depth > MAX_SETTINGS_PARENTS {
            unknown = Some(format!(
                "fast scope stopped looking for Mocha settings after {MAX_SETTINGS_PARENTS} parent folders, so it cannot tell which test files would run"
            ));
            break;
        }
        for name in MOCHA_SETTINGS_NAMES {
            match exists(&dir.join(name)) {
                Ok(true) => {
                    let text = settings_file_text(root, dir, name);
                    if !found.contains(&text) {
                        found.push(text);
                    }
                }
                Ok(false) => {}
                Err(_) => {
                    unknown = Some(format!(
                        "fast scope could not check {} for Mocha settings, so it cannot tell which test files would run",
                        folder_text(dir)
                    ));
                    break 'folders;
                }
            }
        }
        if dir == root && has_key {
            found.push("package.json (mocha key)".to_string());
        }
    }
    if !found.is_empty() {
        return Err(format!(
            "the project has Mocha settings ({}), which can add test files to, drop test files from or change the result of a run, so fast scope cannot tell which test files would run",
            found.join(", ")
        ));
    }
    unknown.map_or(Ok(()), Err)
}

/// Every fact about the project that a Mocha run depends on, checked when the
/// step is planned and again right before it starts. Returns the canonical root.
pub(crate) fn mocha_project_gate(
    root: &Path,
    launch: &Path,
    options: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    let root = dunce::canonicalize(root).map_err(|_| mocha_not_installed_text())?;
    if let Some(text) = launch_folder_text(MOCHA.display, &root, launch) {
        return Err(text);
    }
    read_mocha_install(&root)?;
    let has_key = read_root_manifest(&root, "mocha")?.contains_key("mocha");
    mocha_settings_gate(&root, launch, has_key, options)?;
    Ok(root)
}

/// Refuses any Mocha setting, which can add or drop test files or start a
/// watcher: a settings file, a `mocha` key in `package.json` (`has_key`) or
/// `MOCHA_OPTIONS`. `root` is canonical. The quick check and the full plan
/// (0878) both ask here.
pub(crate) fn mocha_settings_gate(
    root: &Path,
    launch: &Path,
    has_key: bool,
    options: Option<&std::ffi::OsStr>,
) -> Result<(), String> {
    scan_mocha_settings(root, launch, has_key, &entry_exists)?;
    let blank = |text: &std::ffi::OsStr| text.to_str().is_some_and(|text| text.trim().is_empty());
    if options.is_some_and(|text| !blank(text)) {
        return Err("MOCHA_OPTIONS is set in the environment, which Mocha reads as extra options on top of the command line, so fast scope cannot tell what the run would do".to_string());
    }
    Ok(())
}

/// Names the two folders when `launch` is not the canonical `root`.
fn launch_folder_text(display: &str, root: &Path, launch: &Path) -> Option<String> {
    let root_text = root.display().to_string();
    if launch.as_os_str().is_empty() {
        return Some(format!(
            "ledgerful verify is running from <unknown folder>, not from the repository root {root_text}; fast scope starts {display} in the folder it was launched from, so it plans {display} only when launched from the repository root (run it from {root_text})"
        ));
    }
    let canonical_launch = dunce::canonicalize(launch);
    if matches!(&canonical_launch, Ok(path) if path.as_path() == root) {
        return None;
    }
    let cwd_text = match canonical_launch {
        Ok(path) => path.display().to_string(),
        Err(_) => launch.display().to_string(),
    };
    Some(format!(
        "ledgerful verify is running from {cwd_text}, not from the repository root {root_text}; fast scope starts {display} in the folder it was launched from, so it plans {display} only when launched from the repository root (run it from {root_text})"
    ))
}

pub(crate) fn settings_search_chains(
    root: &Path,
    launch: &Path,
    walk_up: bool,
) -> Vec<Vec<PathBuf>> {
    if !walk_up {
        return vec![vec![root.to_path_buf()]];
    }
    let mut chains = vec![root.ancestors().map(Path::to_path_buf).collect::<Vec<_>>()];
    if launch.is_absolute() && launch != root {
        chains.push(
            launch
                .ancestors()
                .map(Path::to_path_buf)
                .collect::<Vec<_>>(),
        );
    }
    chains
}

fn escape_control(text: &str) -> String {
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

/// A folder as refusals print it, without a slash at the end.
fn folder_text(dir: &Path) -> String {
    let text = dunce::canonicalize(dir)
        .unwrap_or_else(|_| dir.to_path_buf())
        .display()
        .to_string()
        .replace('\\', "/");
    escape_control(text.trim_end_matches('/'))
}

fn settings_file_text(root: &Path, dir: &Path, name: &str) -> String {
    let is_root = dir == root || dunce::canonicalize(dir).is_ok_and(|path| path.as_path() == root);
    if is_root {
        name.to_string()
    } else {
        format!("{}/{name}", folder_text(dir))
    }
}

fn settings_mention_text(root: &Path, dir: &Path, name: &str) -> String {
    let file = settings_file_text(root, dir, name);
    format!(
        "the Vitest settings file {file} mentions `mergeReports`, a setting that makes Vitest replay saved results instead of running tests, so fast scope cannot show that any test ran; use the full check with verify.mode = \"explicit\" and your own [[verify.steps]] instead"
    )
}

fn settings_unreadable_text(root: &Path, dir: &Path, name: &str) -> String {
    let file = settings_file_text(root, dir, name);
    format!(
        "the Vitest settings file {file} could not be read as UTF-8 text of at most 1 MiB, so fast scope cannot tell whether it makes Vitest replay saved results instead of running tests; use the full check with verify.mode = \"explicit\" and your own [[verify.steps]] instead"
    )
}

fn read_vitest_settings(root: &Path, launch: &Path, walk_up: bool) -> Result<(), String> {
    for chain in settings_search_chains(root, launch, walk_up) {
        for dir in chain {
            let mut holds_any = false;
            for name in VITEST_LOOKUP_NAMES {
                let path = dir.join(name);
                let file = match credentials::open_no_follow(&path) {
                    Ok(file) => file,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return Err(settings_unreadable_text(root, &dir, name)),
                };
                holds_any = true;
                if credentials::handle_is_regular_file(&file).is_err() {
                    return Err(settings_unreadable_text(root, &dir, name));
                }
                let mut bytes = Vec::new();
                let mut limited = file.take(MAX_SETTINGS_BYTES + 1);
                if limited.read_to_end(&mut bytes).is_err()
                    || bytes.len() as u64 > MAX_SETTINGS_BYTES
                {
                    return Err(settings_unreadable_text(root, &dir, name));
                }
                let text = match String::from_utf8(bytes) {
                    Ok(text) => text,
                    Err(_) => return Err(settings_unreadable_text(root, &dir, name)),
                };
                if text.contains("mergeReports") {
                    return Err(settings_mention_text(root, &dir, name));
                }
            }
            if holds_any {
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn vitest_project_gate(
    root: &Path,
    launch: &Path,
) -> Result<&'static VitestRelease, String> {
    let canonical_root = match dunce::canonicalize(root) {
        Ok(path) => path,
        Err(_) => return Err(vitest_not_installed_text()),
    };
    if let Some(text) = launch_folder_text(VITEST.display, &canonical_root, launch) {
        return Err(text);
    }
    let release = read_vitest_install(&canonical_root)?;
    read_vitest_settings(&canonical_root, launch, release.settings_walk_up)?;
    Ok(release)
}

/// Records which Mocha or Jest is installed when the run starts, so that no later
/// step starts another copy. Vitest steps carry their planned release instead.
pub(crate) fn pin_installs(steps: &mut [Option<RunnerStep>], root: &Path) {
    for step in steps.iter_mut().flatten() {
        if std::ptr::eq(step.kind, &MOCHA) || std::ptr::eq(step.kind, &JEST) {
            // One that cannot be read now equals no copy that appears later.
            let unread = || InstalledCopy {
                version: "none".to_string(),
                folder: PathBuf::new(),
            };
            step.installed = Some(installed_copy(step.kind, root).unwrap_or_else(unread));
        }
    }
}

fn installed_copy(kind: &RunnerKind, root: &Path) -> Option<InstalledCopy> {
    let install = if std::ptr::eq(kind, &MOCHA) {
        &MOCHA_INSTALL
    } else if std::ptr::eq(kind, &JEST) {
        &JEST_INSTALL
    } else {
        return None;
    };
    let (version, _) = read_install(root, install).ok()?;
    let folder = std::fs::canonicalize(root.join("node_modules").join(install.package)).ok()?;
    Some(InstalledCopy { version, folder })
}

fn same_install(step: &RunnerStep, root: &Path) -> Result<(), String> {
    let Some(then) = &step.installed else {
        return Ok(());
    };
    let now = installed_copy(step.kind, root);
    if now.as_ref() == Some(then) {
        return Ok(());
    }
    let now = now.map_or_else(|| "none".to_string(), |copy| copy.version);
    Err(format!(
        "the installed {} is not the copy this run started with (version {} then, {now} now)",
        step.kind.display, then.version
    ))
}

pub(crate) fn recheck_before_spawn(
    step: &RunnerStep,
    root: &Path,
    launch: &Path,
) -> Result<(), String> {
    let display = step.kind.display;
    let refuse = |text: String| {
        format!("refusing to start {display}: the project changed after planning, {text}")
    };
    if std::ptr::eq(step.kind, &MOCHA) {
        let options = std::env::var_os("MOCHA_OPTIONS");
        return mocha_project_gate(root, launch, options.as_deref())
            .and_then(|_| same_install(step, root))
            .map_err(refuse);
    }
    if std::ptr::eq(step.kind, &JEST) {
        return jest_project_gate(root, launch)
            .and_then(|_| same_install(step, root))
            .map_err(refuse);
    }
    let canonical_root = match dunce::canonicalize(root) {
        Ok(path) => path,
        Err(_) => return Err(refuse(vitest_not_installed_text())),
    };
    if let Some(text) = launch_folder_text(VITEST.display, &canonical_root, launch) {
        return Err(refuse(text));
    }
    let installed = match read_vitest_install(&canonical_root) {
        Ok(release) => release,
        Err(text) => return Err(refuse(text)),
    };
    if installed.version != step.expected_version {
        return Err(format!(
            "refusing to start {display}: the project changed after planning, the installed Vitest is {}; this step was planned for {}",
            installed.version, step.expected_version
        ));
    }
    let planned = match VITEST_RELEASES
        .iter()
        .find(|release| release.version == step.expected_version)
    {
        Some(release) => release,
        None => {
            return Err(refuse(format!(
                "the planned Vitest release {} is not one this build plans",
                step.expected_version
            )));
        }
    };
    if let Err(text) = read_vitest_settings(&canonical_root, launch, planned.settings_walk_up) {
        return Err(refuse(text));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    fn args_for(file: &str, release: &VitestRelease, ordinal: u32) -> Vec<String> {
        let mut args = vec![
            VITEST_ENTRY.to_string(),
            "related".to_string(),
            file.to_string(),
        ];
        args.extend(vitest_flag_list(release, ordinal));
        args
    }

    fn planned_step(
        file: &str,
        release: &VitestRelease,
        ordinal: u32,
    ) -> (Vec<String>, RunnerStep) {
        let args = args_for(file, release, ordinal);
        let step = match recognise(&args) {
            RunnerRecognition::Runner(step) => step,
            other => panic!("expected Runner, got {other:?}"),
        };
        (args, step)
    }

    fn malformed_reason(args: &[String]) -> String {
        match recognise(args) {
            RunnerRecognition::Malformed(reason) => reason,
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    fn assert_malformed(args: &[String], expected: &str) {
        assert_eq!(malformed_reason(args), expected);
    }

    fn good(token: &str, version: &str) -> String {
        format!(
            "{{\"schema\":1,\"token\":\"{token}\",\"version\":\"{version}\",\"configuredReplay\":false,\"stateReplay\":false,\"typecheck\":false,\"fsModuleCache\":false}}\n"
        )
    }

    fn report_json_with_results(
        passed: u64,
        failed: u64,
        pending: u64,
        todo: u64,
        results: &str,
    ) -> String {
        let total = passed
            .saturating_add(failed)
            .saturating_add(pending)
            .saturating_add(todo);
        format!(
            "{{\"numTotalTestSuites\":1,\"numPassedTestSuites\":1,\"numFailedTestSuites\":0,\"numPendingTestSuites\":0,\"numTotalTests\":{total},\"numPassedTests\":{passed},\"numFailedTests\":{failed},\"numPendingTests\":{pending},\"numTodoTests\":{todo},\"success\":true,\"testResults\":{results}}}"
        )
    }

    fn assertion_list(passed: u64, failed: u64, pending: u64, todo: u64) -> String {
        [
            ("passed", passed),
            ("failed", failed),
            ("skipped", pending),
            ("todo", todo),
        ]
        .into_iter()
        .flat_map(|(status, count)| {
            let entry = format!("{{\"title\":\"t\",\"status\":\"{status}\"}}");
            std::iter::repeat_n(entry, count.min(9) as usize)
        })
        .collect::<Vec<_>>()
        .join(",")
    }

    fn report_json(passed: u64, failed: u64, pending: u64, todo: u64) -> String {
        let list = assertion_list(passed, failed, pending, todo);
        let results = if list.is_empty() {
            "[]".to_string()
        } else {
            format!(
                "[{{\"name\":\"x\",\"status\":\"passed\",\"assertionResults\":[{list}],\"message\":\"\"}}]"
            )
        };
        report_json_with_results(passed, failed, pending, todo, &results)
    }

    fn expectation(token: &str, version: &'static str) -> ReceiptExpectation {
        ReceiptExpectation {
            token: token.to_string(),
            version,
        }
    }

    fn parse_parts(
        report: &FileRead,
        receipt: &FileRead,
        expect: &ReceiptExpectation,
    ) -> Result<TestCounts, ParseFault> {
        vitest_parse(&RunnerEvidence::ReportJson {
            report,
            receipt,
            expect,
        })
    }

    fn result_with(exit_code: i32, stderr: &str) -> ExecutionResult {
        ExecutionResult {
            exit_code,
            stdout: String::new(),
            stderr: stderr.to_string(),
            duration: Duration::from_millis(1),
            truncated: false,
        }
    }

    fn receipt_path(invocation: &ReportInvocation, token: &str) -> PathBuf {
        invocation
            .folder
            .join(format!("{RECEIPT_FILE_PREFIX}{token}.json"))
    }

    fn module_path(invocation: &ReportInvocation, token: &str) -> PathBuf {
        invocation
            .folder
            .join(format!("{REPORTER_FILE_PREFIX}{token}.mjs"))
    }

    fn report_path(invocation: &ReportInvocation, ordinal: u32) -> PathBuf {
        invocation.folder.join(format!("vitest-{ordinal}.json"))
    }

    #[cfg(unix)]
    fn make_dir_link(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).expect("symbolic link");
    }

    #[cfg(unix)]
    fn remove_dir_link(link: &Path) {
        let _ = std::fs::remove_file(link);
    }

    /// `mklink` reads a forward slash as the start of a switch.
    #[cfg(windows)]
    fn mklink_path(path: &Path) -> String {
        path.to_string_lossy().replace('/', "\\")
    }

    #[cfg(windows)]
    fn make_dir_link(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(mklink_path(link))
            .arg(mklink_path(target))
            .status()
            .expect("run mklink");
        assert!(status.success(), "junction must be created");
    }

    #[cfg(windows)]
    fn remove_dir_link(link: &Path) {
        let _ = std::fs::remove_dir(link);
    }

    #[test]
    fn runner_evidence_recognition_is_three_way_and_spelling_pinned() {
        let release_4 = &VITEST_RELEASES[0];
        let release_5 = &VITEST_RELEASES[1];
        assert_eq!(release_4.version, "4.1.12");
        assert_eq!(release_5.version, "5.1.2");
        assert!(release_4.settings_walk_up);
        assert!(!release_5.settings_walk_up);
        let base: [&str; 9] = [
            "--run",
            "--passWithNoTests=false",
            "--update=none",
            "--testNamePattern=.",
            "--clearCache=false",
            "--no-listTags",
            "--standalone=false",
            "--dangerouslyIgnoreUnhandledErrors=false",
            "--allowOnly=false",
        ];
        assert_eq!(VITEST_BASE_FLAGS, base);
        let expected_5: Vec<String> = [
            "--run",
            "--passWithNoTests=false",
            "--update=none",
            "--testNamePattern=.",
            "--clearCache=false",
            "--no-listTags",
            "--standalone=false",
            "--dangerouslyIgnoreUnhandledErrors=false",
            "--allowOnly=false",
            "--fsModuleCache=false",
            "--reporter=default",
            "--reporter=json",
            "--outputFile=.ledgerful/tmp/runner-reports/vitest-1.json",
            "--reporter=./.ledgerful/tmp/runner-reports/reporter-1.mjs",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let expected_4: Vec<String> = expected_5
            .iter()
            .filter(|flag| flag.as_str() != "--fsModuleCache=false")
            .cloned()
            .collect();
        assert_eq!(vitest_flag_list(release_5, 1), expected_5);
        assert_eq!(vitest_flag_list(release_4, 1), expected_4);
        for release in [release_4, release_5] {
            let args = args_for("src/a.js", release, 1);
            match recognise(&args) {
                RunnerRecognition::Runner(step) => {
                    assert_eq!(step.expected_version, release.version);
                    assert_eq!(
                        step.source,
                        EvidenceSource::ReportFile {
                            stem: "vitest",
                            ordinal: 1
                        }
                    );
                    assert!(std::ptr::eq(step.kind, &VITEST));
                }
                other => panic!("expected Runner, got {other:?}"),
            }
            for ordinal in [1u32, 4, 9999] {
                let (args, step) = planned_step("src/a.js", release, ordinal);
                assert_eq!(
                    step.source,
                    EvidenceSource::ReportFile {
                        stem: "vitest",
                        ordinal
                    },
                    "{} {ordinal} {args:?}",
                    release.version
                );
                assert_eq!(step.expected_version, release.version);
            }
        }
        for first in ["node", "other.mjs", "node_modules/ava/entrypoints/cli.mjs"] {
            let args = vec![
                first.to_string(),
                "related".to_string(),
                "src/a.js".to_string(),
            ];
            assert!(
                matches!(recognise(&args), RunnerRecognition::Unrelated),
                "{first}"
            );
        }
        assert!(matches!(recognise(&[]), RunnerRecognition::Unrelated));
        for first in [
            "./node_modules/vitest/vitest.mjs",
            "node_modules\\vitest\\vitest.mjs",
            "NODE_MODULES/vitest/vitest.mjs",
            "node_modules/vitest/./vitest.mjs",
            "/abs/node_modules/vitest/vitest.mjs",
            "node_modules/vitest/vitest.mjs ",
            "node_modules/vitest/dist/vitest.mjs",
            "vitest.mjs",
        ] {
            let mut args = args_for("src/a.js", release_5, 1);
            args[0] = first.to_string();
            assert_malformed(&args, "entry path is not the planned form");
        }
        let base_args = || args_for("src/a.js", release_5, 1);
        let flags_malformed = "flags are not a planned Vitest flag list";
        let report_malformed = "missing or malformed report argument";

        let mut args = base_args();
        let cache_index = args
            .iter()
            .position(|arg| arg == "--fsModuleCache=false")
            .unwrap();
        args.remove(cache_index);
        match recognise(&args) {
            RunnerRecognition::Runner(step) => assert_eq!(step.expected_version, "4.1.12"),
            other => panic!("expected Runner planned for 4.1.12, got {other:?}"),
        }

        let mut args = args_for("src/a.js", release_4, 1);
        args.push("--fsModuleCache=false".to_string());
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        let last = args.len() - 1;
        args.remove(last);
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        args.push("--reporter=./.ledgerful/tmp/runner-reports/reporter-1.mjs".to_string());
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        let last = args.len() - 1;
        args[last] = "--reporter=./.ledgerful/tmp/runner-reports/reporter-2.mjs".to_string();
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        let last = args.len() - 1;
        args[last] = "--reporter=./.ledgerful/tmp/runner-reports/../reporter-1.mjs".to_string();
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        let last = args.len() - 1;
        args[last] = "--reporter=.ledgerful\\tmp\\runner-reports\\reporter-1.mjs".to_string();
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        let last = args.len() - 1;
        args[last] = "--reporter=/abs/reporter-1.mjs".to_string();
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        let output_index = args
            .iter()
            .position(|arg| arg.starts_with(OUTPUT_FILE_FLAG))
            .unwrap();
        args.remove(output_index);
        assert_malformed(&args, report_malformed);

        let mut args = base_args();
        let output = args[output_index].clone();
        args.push(output);
        assert_malformed(&args, report_malformed);

        let mut args = base_args();
        args[output_index] = format!("--outputFile.json={REPORT_DIR}/vitest-1.json");
        assert_malformed(&args, report_malformed);

        let mut args = base_args();
        args[output_index] = "--outputFile".to_string();
        assert_malformed(&args, report_malformed);

        for report_name in [
            "vitest-0.json",
            "vitest-01.json",
            "vitest-10000.json",
            "vitest-1.json.bak",
            "VITEST-1.json",
        ] {
            let mut args = base_args();
            args[output_index] = format!("{OUTPUT_FILE_FLAG}{REPORT_DIR}/{report_name}");
            assert_malformed(&args, report_malformed);
        }

        let mut args = base_args();
        args[output_index] = format!("{OUTPUT_FILE_FLAG}./{REPORT_DIR}/vitest-1.json");
        assert_malformed(&args, report_malformed);

        let mut args = base_args();
        let json_index = args
            .iter()
            .position(|arg| arg == "--reporter=json")
            .unwrap();
        args.remove(json_index);
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        args.push("--reporter=json".to_string());
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        let default_index = args
            .iter()
            .position(|arg| arg == "--reporter=default")
            .unwrap();
        args.remove(default_index);
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        args.push("--extra".to_string());
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        args.swap(3, 4);
        assert_malformed(&args, flags_malformed);

        let mut args = base_args();
        args[1] = "run".to_string();
        assert_malformed(&args, "not a related run");
    }

    #[test]
    fn runner_evidence_vitest_counts_parse_table() {
        let counting = "0123456789abcdef".repeat(2);
        let token = counting.as_str();
        let expect = expectation(token, "5.1.2");
        let receipt_bytes = good(token, "5.1.2").into_bytes();
        let receipt = FileRead::Bytes(receipt_bytes);
        let parsed = parse_parts(
            &FileRead::Bytes(report_json(3, 0, 2, 1).into_bytes()),
            &receipt,
            &expect,
        );
        assert_eq!(
            parsed,
            Ok(TestCounts {
                passed: 3,
                failed: 0,
                pending: 2,
                todo: 1
            })
        );
        let extra =
            report_json(3, 0, 2, 1).replace("\"success\":true", "\"success\":true,\"extra\":1");
        assert_eq!(
            parse_parts(&FileRead::Bytes(extra.into_bytes()), &receipt, &expect),
            Ok(TestCounts {
                passed: 3,
                failed: 0,
                pending: 2,
                todo: 1
            })
        );
        let missing_results = report_json(3, 0, 2, 1).replace("\"testResults\"", "\"other\"");
        assert_eq!(
            parse_parts(
                &FileRead::Bytes(missing_results.into_bytes()),
                &receipt,
                &expect
            ),
            Err(ParseFault::Unreadable)
        );
        let object_results = report_json_with_results(3, 0, 0, 0, "{}");
        assert_eq!(
            parse_parts(
                &FileRead::Bytes(object_results.into_bytes()),
                &receipt,
                &expect
            ),
            Err(ParseFault::Unreadable)
        );
        let empty_results = report_json_with_results(3, 0, 0, 0, "[]");
        assert_eq!(
            parse_parts(
                &FileRead::Bytes(empty_results.into_bytes()),
                &receipt,
                &expect
            ),
            Err(ParseFault::Unreadable)
        );
        let scalar_entry = report_json_with_results(3, 0, 0, 0, "[1]");
        assert_eq!(
            parse_parts(
                &FileRead::Bytes(scalar_entry.into_bytes()),
                &receipt,
                &expect
            ),
            Err(ParseFault::Unreadable)
        );
        let no_assertions = report_json_with_results(3, 0, 0, 0, "[{\"name\":\"x\"}]");
        assert_eq!(
            parse_parts(
                &FileRead::Bytes(no_assertions.into_bytes()),
                &receipt,
                &expect
            ),
            Err(ParseFault::Unreadable)
        );
        let all_zero = parse_parts(
            &FileRead::Bytes(report_json(0, 0, 0, 0).into_bytes()),
            &receipt,
            &expect,
        );
        assert_eq!(
            all_zero,
            Ok(TestCounts {
                passed: 0,
                failed: 0,
                pending: 0,
                todo: 0
            })
        );
        for key in [
            "numPassedTests",
            "numFailedTests",
            "numPendingTests",
            "numTodoTests",
        ] {
            let mut value: serde_json::Value =
                serde_json::from_str(&report_json(3, 0, 2, 1)).unwrap();
            value.as_object_mut().unwrap().remove(key);
            let bytes = serde_json::to_vec(&value).unwrap();
            assert_eq!(
                parse_parts(&FileRead::Bytes(bytes), &receipt, &expect),
                Err(ParseFault::Unreadable),
                "{key}"
            );
        }
        for replacement in ["\"1\"", "-1", "1.5", "1.0", "null"] {
            let body = report_json(3, 0, 2, 1).replace(
                "\"numPassedTests\":3",
                &format!("\"numPassedTests\":{replacement}"),
            );
            assert_eq!(
                parse_parts(&FileRead::Bytes(body.into_bytes()), &receipt, &expect),
                Err(ParseFault::Unreadable),
                "{replacement}"
            );
        }
        for (label, bytes) in [
            ("top_array", "[1,2,3]".as_bytes().to_vec()),
            ("empty", Vec::new()),
            ("object", "{}".as_bytes().to_vec()),
            ("non_utf8", vec![0xff, 0xfe]),
        ] {
            assert_eq!(
                parse_parts(&FileRead::Bytes(bytes), &receipt, &expect),
                Err(ParseFault::Unreadable),
                "{label}"
            );
        }
        assert_eq!(
            parse_parts(&FileRead::Missing, &receipt, &expect),
            Err(ParseFault::ReportMissing)
        );
        assert_eq!(
            vitest_parse(&RunnerEvidence::Stdout("  1 passing")),
            Err(ParseFault::Unreadable)
        );
        let max_body = report_json(u64::MAX, u64::MAX, 0, 0);
        let max_counts =
            parse_parts(&FileRead::Bytes(max_body.into_bytes()), &receipt, &expect).unwrap();
        assert_eq!(max_counts.passed, u64::MAX);
        assert_eq!(max_counts.failed, u64::MAX);
        assert_eq!(max_counts.executed(), u64::MAX);
    }

    #[test]
    fn runner_evidence_report_verdict_must_agree_with_the_exit_code() {
        let suites = |body: String, count: u64| {
            body.replace(
                "\"numFailedTestSuites\":0",
                &format!("\"numFailedTestSuites\":{count}"),
            )
        };
        let unsuccessful = |body: String| body.replace("\"success\":true", "\"success\":false");
        let parse = |body: String| vitest_counts(body.as_bytes());
        assert_eq!(
            parse(unsuccessful(suites(report_json(3, 0, 0, 0), 1))),
            Err(ParseFault::FailedSuites(1))
        );
        assert_eq!(
            parse(suites(report_json(3, 0, 0, 0), 2)),
            Err(ParseFault::FailedSuites(2))
        );
        assert_eq!(
            parse(unsuccessful(suites(report_json(0, 0, 0, 0), 1))),
            Err(ParseFault::FailedSuites(1))
        );
        assert_eq!(
            parse(unsuccessful(report_json(3, 0, 0, 0))),
            Err(ParseFault::NotSuccessful)
        );
        // Three passed, one skipped, one to do: five tests, no more, no fewer.
        assert!(parse(report_json(3, 0, 1, 1)).is_ok());
        for total in [0, 4, 6] {
            let body = report_json(3, 0, 1, 1)
                .replace("\"numTotalTests\":5", &format!("\"numTotalTests\":{total}"));
            assert_eq!(parse(body), Err(ParseFault::Inconsistent), "{total}");
        }
        // No suite at all beside a listed file, and a sum that overflows.
        let suites_of = |total: u64, passed: u64, pending: u64| {
            report_json(3, 0, 0, 0)
                .replace(
                    "\"numTotalTestSuites\":1",
                    &format!("\"numTotalTestSuites\":{total}"),
                )
                .replace(
                    "\"numPassedTestSuites\":1",
                    &format!("\"numPassedTestSuites\":{passed}"),
                )
                .replace(
                    "\"numPendingTestSuites\":0",
                    &format!("\"numPendingTestSuites\":{pending}"),
                )
        };
        assert!(parse(suites_of(4, 3, 1)).is_ok());
        for (total, passed, pending) in [(0, 0, 0), (1, 0, 1), (u64::MAX, u64::MAX, 1)] {
            assert_eq!(
                parse(suites_of(total, passed, pending)),
                Err(ParseFault::Inconsistent),
                "{total}"
            );
        }
        // The totals agree, but the list holds one skipped and one to do.
        let unlisted = report_json(0, 0, 1, 1)
            .replace("\"numPassedTests\":0", "\"numPassedTests\":1")
            .replace("\"numTotalTests\":2", "\"numTotalTests\":3");
        assert_eq!(parse(unlisted), Err(ParseFault::Inconsistent));
        for (from, to) in [
            (
                "\"title\":\"t\",\"status\":\"passed\"",
                "\"title\":\"t\",\"status\":\"failed\"",
            ),
            (
                "\"name\":\"x\",\"status\":\"passed\"",
                "\"name\":\"x\",\"status\":\"failed\"",
            ),
            ("\"name\":\"x\",\"status\":\"passed\"", "\"name\":\"x\""),
            ("\"numTotalTestSuites\":1", "\"numTotalTestSuites\":0"),
            ("\"numPendingTestSuites\":0", "\"numPendingTestSuites\":1"),
        ] {
            let body = report_json(3, 0, 0, 0);
            assert!(body.contains(from), "{from}");
            assert_eq!(
                parse(body.replacen(from, to, 1)),
                Err(ParseFault::Inconsistent),
                "{to}"
            );
        }
        assert_eq!(
            parse(
                report_json(3, 0, 0, 0)
                    .replace("\"title\":\"t\",\"status\":\"passed\"", "\"title\":\"t\"")
            ),
            Err(ParseFault::Unreadable)
        );
        // Vitest reports a run that found no test file this way.
        let empty = parse(unsuccessful(report_json(0, 0, 0, 0))).unwrap();
        assert_eq!(empty.executed(), 0);
        // Failed tests keep their own message.
        let failed = parse(unsuccessful(suites(report_json(2, 1, 0, 0), 1))).unwrap();
        assert_eq!(failed.failed, 1);
        for (from, to) in [
            ("\"numTotalTests\":3,", ""),
            ("\"numTotalTestSuites\":1,", ""),
            ("\"numPassedTestSuites\":1,", ""),
            ("\"numPendingTestSuites\":0,", ""),
            ("\"numFailedTestSuites\":0,", ""),
            ("\"numFailedTestSuites\":0", "\"numFailedTestSuites\":\"0\""),
            ("\"success\":true,", ""),
            ("\"success\":true", "\"success\":1"),
        ] {
            let body = report_json(3, 0, 0, 0);
            assert!(body.contains(from), "{from}");
            assert_eq!(
                parse(body.replace(from, to)),
                Err(ParseFault::Unreadable),
                "{from}"
            );
        }
        assert_eq!(
            parse(
                report_json(3, 0, 0, 0)
                    .replace("\"success\":true", "\"success\":false,\"success\":true")
            ),
            Err(ParseFault::Unreadable)
        );
        assert_eq!(
            parse(report_json(3, 0, 0, 0).replace(
                "\"numFailedTests\":0",
                "\"numFailedTests\":1,\"numFailedTests\":0"
            )),
            Err(ParseFault::Unreadable)
        );
        assert_eq!(
            parse(report_json(3, 0, 0, 0).replace(
                "\"name\":\"x\",\"status\":\"passed\"",
                "\"name\":\"x\",\"status\":\"failed\",\"status\":\"passed\""
            )),
            Err(ParseFault::Unreadable)
        );
        assert_eq!(
            parse(report_json(3, 0, 0, 0).replace(
                "\"title\":\"t\",\"status\":\"passed\"",
                "\"title\":\"t\",\"status\":\"failed\",\"status\":\"passed\""
            )),
            Err(ParseFault::Unreadable)
        );
        assert!(parse(report_json(3, 0, 0, 0)).is_ok());
    }

    #[test]
    fn runner_evidence_judge_table_stops_unless_a_test_executed() {
        let one = TestCounts {
            passed: 1,
            failed: 0,
            pending: 0,
            todo: 0,
        };
        assert_eq!(judge("Vitest", one), Ok(StepObservation { counts: one }));
        let none = TestCounts {
            passed: 0,
            failed: 0,
            pending: 2,
            todo: 1,
        };
        assert_eq!(
            judge("Vitest", none),
            Err(
                "Vitest ran no tests for this step (report: 0 passed, 0 failed, 2 skipped, 1 todo)"
                    .to_string()
            )
        );
        let mixed = TestCounts {
            passed: 2,
            failed: 1,
            pending: 0,
            todo: 0,
        };
        assert_eq!(
            judge("Vitest", mixed),
            Err("Vitest's test report lists 1 failed test(s) although Vitest exited 0".to_string())
        );
        let failed_only = TestCounts {
            passed: 0,
            failed: 3,
            pending: 0,
            todo: 0,
        };
        assert_eq!(
            judge("Vitest", failed_only),
            Err("Vitest's test report lists 3 failed test(s) although Vitest exited 0".to_string())
        );
    }

    #[test]
    fn runner_evidence_finish_step_table() {
        let release = &VITEST_RELEASES[1];
        let stop_prefix = |reason: &str| {
            format!("Could not verify: {reason}. The step cannot be counted as a pass.")
        };
        let case = |setup: &dyn Fn(&ReportInvocation, u32, &str), exit_code: i32| {
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let tmp = tempfile::tempdir().unwrap();
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            invocation.prepare_step(&mut args, &step).unwrap();
            let token = invocation.tokens[0].1.clone();
            setup(&invocation, 1, &token);
            let mut result = result_with(exit_code, "old stderr\n");
            let observation = finish_step(&step, &invocation, &mut result);
            (tmp, invocation, result, observation)
        };
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(3, 0, 0, 0))
                        .unwrap();
                },
                1,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 1);
            assert_eq!(result.stderr, "old stderr\n");
            assert!(!report_path(&invocation, 1).exists());
            assert!(!receipt_path(&invocation, &invocation.tokens[0].1).exists());
            let folder = invocation.folder.clone();
            drop(invocation);
            assert!(!folder.exists());
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(0, 0, 0, 0))
                        .unwrap();
                },
                1,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 1);
            assert_eq!(result.stderr, "old stderr\n");
            assert!(!report_path(&invocation, 1).exists());
            let folder = invocation.folder.clone();
            drop(invocation);
            assert!(!folder.exists());
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(3, 0, 0, 0))
                        .unwrap();
                },
                125,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            assert_eq!(result.stderr, "old stderr\n");
            assert!(!result.stderr.contains("Could not verify"));
            assert!(!report_path(&invocation, 1).exists());
            let folder = invocation.folder.clone();
            drop(invocation);
            assert!(!folder.exists());
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(3, 0, 2, 1))
                        .unwrap();
                },
                0,
            );
            assert_eq!(
                observation,
                Some(StepObservation {
                    counts: TestCounts {
                        passed: 3,
                        failed: 0,
                        pending: 2,
                        todo: 1
                    }
                })
            );
            assert_eq!(result.exit_code, 0);
            assert_eq!(result.stderr, "old stderr\n");
            assert!(!report_path(&invocation, 1).exists());
            assert!(!receipt_path(&invocation, &invocation.tokens[0].1).exists());
            drop(invocation);
        }
        {
            let expected_reason =
                "Vitest ran no tests for this step (report: 0 passed, 0 failed, 2 skipped, 1 todo)";
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(0, 0, 2, 1))
                        .unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, VERIFY_STEP_NO_TESTS_EXIT_CODE);
            let prefix = stop_prefix(expected_reason);
            assert!(result.stderr.starts_with(&prefix), "{}", result.stderr);
            assert!(result.stderr.ends_with("old stderr\n"), "{}", result.stderr);
            drop(invocation);
        }
        {
            let expected_reason =
                "Vitest's test report lists 1 failed test(s) although Vitest exited 0";
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(2, 1, 0, 0))
                        .unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, VERIFY_STEP_NO_TESTS_EXIT_CODE);
            let prefix = stop_prefix(expected_reason);
            assert!(result.stderr.starts_with(&prefix), "{}", result.stderr);
            assert!(result.stderr.ends_with("old stderr\n"), "{}", result.stderr);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, _ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let expected = stop_prefix(&format!(
                "Vitest wrote no test report at {}/vitest-1.json",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), "").unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let expected = stop_prefix(&format!(
                "Vitest's test report at {}/vitest-1.json could not be read",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    let mut bytes = report_json(3, 0, 0, 0).into_bytes();
                    bytes.resize(MAX_REPORT_BYTES as usize, b' ');
                    std::fs::write(report_path(invocation, ordinal), bytes).unwrap();
                },
                0,
            );
            assert!(observation.is_some());
            assert_eq!(result.exit_code, 0);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    let mut bytes = report_json(3, 0, 0, 0).into_bytes();
                    bytes.resize((MAX_REPORT_BYTES + 1) as usize, b' ');
                    std::fs::write(report_path(invocation, ordinal), bytes).unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let expected = stop_prefix(&format!(
                "Vitest's test report at {}/vitest-1.json could not be read",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::create_dir(report_path(invocation, ordinal)).unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let expected = stop_prefix(&format!(
                "Vitest's test report at {}/vitest-1.json could not be read",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, _token| {
                    std::fs::write(report_path(invocation, ordinal), report_json(3, 0, 0, 0))
                        .unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let token = invocation.tokens[0].1.clone();
            let expected = stop_prefix(&format!(
                "Vitest left no Ledgerful run receipt at {}/receipt-{token}.json, so this run cannot be tied to this step",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    let base = good(token, "5.1.2").trim_end().to_string();
                    let padding = " ".repeat(4097 - base.len());
                    let oversize = format!("{base}{padding}");
                    assert_eq!(oversize.len(), 4097);
                    std::fs::write(receipt_path(invocation, token), oversize).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(3, 0, 0, 0))
                        .unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let token = invocation.tokens[0].1.clone();
            let expected = stop_prefix(&format!(
                "the Ledgerful run receipt at {}/receipt-{token}.json could not be read or does not belong to this step",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            drop(invocation);
        }
        {
            let (_tmp, invocation, result, observation) = case(
                &|invocation, ordinal, token| {
                    std::fs::write(receipt_path(invocation, token), good(token, "5.1.2")).unwrap();
                    std::fs::write(report_path(invocation, ordinal), report_json(3, 0, 0, 0))
                        .unwrap();
                    std::fs::write(module_path(invocation, token), "// overwritten\n").unwrap();
                },
                0,
            );
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let token = invocation.tokens[0].1.clone();
            let expected = stop_prefix(&format!(
                "the Ledgerful run receipt at {}/receipt-{token}.json could not be read or does not belong to this step",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            drop(invocation);
        }
        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("target.json");
            let body = report_json(3, 0, 0, 0);
            std::fs::write(&target, &body).unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            invocation.prepare_step(&mut args, &step).unwrap();
            let token = invocation.tokens[0].1.clone();
            std::fs::write(receipt_path(&invocation, &token), good(&token, "5.1.2")).unwrap();
            std::os::unix::fs::symlink(&target, report_path(&invocation, 1)).unwrap();
            let mut result = result_with(0, "old stderr\n");
            let observation = finish_step(&step, &invocation, &mut result);
            assert!(observation.is_none());
            assert_eq!(result.exit_code, 125);
            let expected = stop_prefix(&format!(
                "Vitest's test report at {}/vitest-1.json could not be read",
                invocation.rel
            ));
            assert!(result.stderr.starts_with(&expected), "{}", result.stderr);
            assert_eq!(std::fs::read(&target).unwrap(), body.into_bytes());
            drop(invocation);
        }
    }

    #[test]
    fn runner_evidence_tests_clause_and_assurance_reconcile_table() {
        assert!(tests_ran(&[], 0).is_none());
        assert!(tests_ran(&[], 1).is_none());
        let obs_three = StepObservation {
            counts: TestCounts {
                passed: 3,
                failed: 0,
                pending: 0,
                todo: 0,
            },
        };
        let three = Some(obs_three);
        let two = Some(StepObservation {
            counts: TestCounts {
                passed: 2,
                failed: 0,
                pending: 0,
                todo: 0,
            },
        });
        assert!(tests_ran(&[three, two], 3).is_none());
        assert!(tests_ran(&[three, None], 2).is_none());
        let sum = tests_ran(&[three, two], 2).unwrap();
        assert_eq!(
            sum.clause(),
            "5 tests ran, as the runner reported; a quick check can miss affected tests."
        );
        let one = tests_ran(
            &[Some(StepObservation {
                counts: TestCounts {
                    passed: 1,
                    failed: 0,
                    pending: 0,
                    todo: 0,
                },
            })],
            1,
        )
        .unwrap();
        assert_eq!(
            one.clause(),
            "1 test ran, as the runner reported; a quick check can miss affected tests."
        );
        let huge = tests_ran(
            &[
                Some(StepObservation {
                    counts: TestCounts {
                        passed: u64::MAX,
                        failed: 0,
                        pending: 0,
                        todo: 0,
                    },
                }),
                Some(StepObservation {
                    counts: TestCounts {
                        passed: u64::MAX,
                        failed: 0,
                        pending: 0,
                        todo: 0,
                    },
                }),
            ],
            2,
        )
        .unwrap();
        assert_eq!(
            huge.clause(),
            format!(
                "{} tests ran, as the runner reported; a quick check can miss affected tests.",
                u64::MAX
            )
        );
        assert_eq!(
            obs_three.clause(),
            "3 tests ran, as the runner reported; a quick check can miss affected tests."
        );
        let obs_one = StepObservation {
            counts: TestCounts {
                passed: 1,
                failed: 0,
                pending: 0,
                todo: 0,
            },
        };
        assert_eq!(obs_one.clause(), one.clause());
        use crate::verify::assurance::{
            AssurancePlanSource, ExclusionsStatus, ExecutionAssuranceJson, ExecutionState,
            SelectionCompleteness, TestCaseCountStatus, TestCommandEvidence, format_assurance_line,
        };
        let packet = ExecutionAssuranceJson {
            schema_version: 1,
            plan_source: AssurancePlanSource::AutoPolicy,
            execution: ExecutionState::ResultsRecorded,
            planned_steps: 1,
            recorded_steps: 1,
            passed_steps: 1,
            failed_steps: 0,
            test_command_evidence: TestCommandEvidence::Attempted,
            test_cases_run: None,
            test_case_count_status: TestCaseCountStatus::Unavailable,
            selection_completeness: SelectionCompleteness::NotEstablished,
            exclusions_status: ExclusionsStatus::NotInventoried,
            limitation_codes: Vec::new(),
        };
        let line = format_assurance_line(&packet);
        assert!(line.contains("test-case count unavailable"));
        let reconciled = reconcile_assurance_line(line.clone(), Some(&sum));
        let expected = line.replace(
            "test-case count unavailable",
            "test cases executed: 5, from the runner's report",
        );
        assert_eq!(reconciled, expected);
        assert_eq!(reconcile_assurance_line(line.clone(), None), line);
        assert_eq!(
            reconcile_assurance_line("a line without the phrase".to_string(), Some(&sum)),
            "a line without the phrase"
        );
        assert_eq!(
            reconcile_assurance_line(
                "x test-case count unavailable y test-case count unavailable z".to_string(),
                Some(&sum)
            ),
            "x test cases executed: 5, from the runner's report y test-case count unavailable z"
        );
    }

    #[test]
    fn runner_evidence_gate_applies_only_to_fast_auto_plans_without_a_fallback_reason() {
        let plan = |source: Option<PlanSource>, fallback_reason: Option<&str>, refused: bool| {
            VerificationPlan {
                source,
                steps: Vec::new(),
                fallback_reason: fallback_reason.map(str::to_string),
                refused,
            }
        };
        let auto = plan(Some(PlanSource::AutoPolicy), None, false);
        assert!(applies(false, VerifyScope::Fast, Some(&auto)));
        assert!(!applies(true, VerifyScope::Fast, Some(&auto)));
        assert!(!applies(false, VerifyScope::Full, Some(&auto)));
        for source in [
            Some(PlanSource::ExplicitConfig),
            Some(PlanSource::HistoricalRulesFallback),
            Some(PlanSource::Manual),
            None,
        ] {
            let candidate = plan(source.clone(), None, false);
            assert!(
                !applies(false, VerifyScope::Fast, Some(&candidate)),
                "{source:?}"
            );
        }
        assert!(!applies(false, VerifyScope::Fast, None));
        let fallback = plan(
            Some(PlanSource::AutoPolicy),
            Some("shared infrastructure touched"),
            false,
        );
        assert!(!applies(false, VerifyScope::Fast, Some(&fallback)));
        let refused = plan(Some(PlanSource::AutoPolicy), None, true);
        assert!(!applies(false, VerifyScope::Fast, Some(&refused)));
    }

    #[test]
    fn runner_evidence_invocation_dir_is_exclusive_and_contained() {
        let tmp = tempfile::tempdir().unwrap();
        let first = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        let second = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        let first_rel = first.rel.clone();
        let first_folder = first.folder.clone();
        let second_folder = second.folder.clone();
        assert_ne!(first.rel, second.rel);
        assert!(tmp.path().join(&first.rel).is_dir());
        assert!(tmp.path().join(&second.rel).is_dir());
        drop(first);
        assert!(!first_folder.exists());
        assert!(!tmp.path().join(&first_rel).exists());
        assert!(second_folder.is_dir());
        drop(second);
        assert!(!second_folder.exists());
        let reports_parent = tmp.path().join(REPORT_DIR);
        assert!(
            !reports_parent.exists()
                || std::fs::read_dir(&reports_parent).unwrap().next().is_none()
        );
        {
            let tmp = tempfile::tempdir().unwrap();
            let sub = tmp.path().join("sub");
            std::fs::create_dir(&sub).unwrap();
            assert!(ReportInvocation::create(&sub, tmp.path()).is_err());
            assert!(!sub.join(".ledgerful").exists());
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir(tmp.path().join(".ledgerful")).unwrap();
            std::fs::write(tmp.path().join(".ledgerful").join("tmp"), "file").unwrap();
            assert!(ReportInvocation::create(tmp.path(), tmp.path()).is_err());
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let parent = tmp.path().join(".ledgerful").join("tmp");
            std::fs::create_dir_all(&parent).unwrap();
            let link = parent.join("runner-reports");
            make_dir_link(&link, outside.path());
            assert!(ReportInvocation::create(tmp.path(), tmp.path()).is_err());
            assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
            remove_dir_link(&link);
        }
        let release = &VITEST_RELEASES[1];
        for kind in ["file", "dir"] {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            let destination = report_path(&invocation, 1);
            if kind == "file" {
                std::fs::write(&destination, "planted").unwrap();
            } else {
                std::fs::create_dir(&destination).unwrap();
            }
            assert!(invocation.prepare_step(&mut args, &step).is_err(), "{kind}");
            drop(invocation);
        }
        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("target.txt");
            std::fs::write(&target, "keep").unwrap();
            std::os::unix::fs::symlink(&target, report_path(&invocation, 1)).unwrap();
            assert!(invocation.prepare_step(&mut args, &step).is_err());
            drop(invocation);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args_one, step_one) = planned_step("src/a.js", release, 1);
            let (mut args_two, step_two) = planned_step("src/b.js", release, 2);
            let mut one = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            let mut two = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            one.prepare_step(&mut args_one, &step_one).unwrap();
            two.prepare_step(&mut args_two, &step_two).unwrap();
            let token_one = one.tokens[0].1.clone();
            let token_two = two.tokens[0].1.clone();
            assert!(module_path(&one, &token_one).is_file());
            assert!(module_path(&two, &token_two).is_file());
            let sibling = tmp.path().join(REPORT_DIR).join("sibling.txt");
            std::fs::write(&sibling, "keep").unwrap();
            let one_folder = one.folder.clone();
            let two_folder = two.folder.clone();
            drop(one);
            assert!(!one_folder.exists());
            assert!(two_folder.exists());
            assert!(module_path(&two, &token_two).is_file());
            assert!(sibling.is_file());
            drop(two);
            assert!(!two_folder.exists());
            assert!(sibling.is_file());
        }
    }

    #[test]
    fn runner_evidence_concurrent_invocations_never_share_reports() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().to_path_buf();
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                ReportInvocation::create(&path, &path)
            }));
        }
        let mut invocations = Vec::new();
        for handle in handles {
            invocations.push(handle.join().unwrap().unwrap());
        }
        let mut rels = BTreeSet::new();
        for invocation in &invocations {
            assert!(path.join(&invocation.rel).is_dir());
            rels.insert(invocation.rel.clone());
        }
        assert_eq!(rels.len(), 8);
        for invocation in &invocations {
            assert_eq!(
                report_folder_identity(&invocation.folder).unwrap(),
                invocation.identity
            );
        }
        let folders: Vec<PathBuf> = invocations.iter().map(|item| item.folder.clone()).collect();
        drop(invocations);
        for folder in folders {
            assert!(!folder.exists());
        }
        let release = &VITEST_RELEASES[1];
        let (mut args_a, step) = planned_step("src/a.js", release, 1);
        let mut args_b = args_for("src/a.js", release, 1);
        let mut inv_a = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        let mut inv_b = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        inv_a.prepare_step(&mut args_a, &step).unwrap();
        inv_b.prepare_step(&mut args_b, &step).unwrap();
        let destination = |args: &[String]| {
            args.iter()
                .find_map(|arg| arg.strip_prefix(OUTPUT_FILE_FLAG))
                .unwrap()
                .to_string()
        };
        let dest_a = destination(&args_a);
        let dest_b = destination(&args_b);
        assert_ne!(dest_a, dest_b);
        assert!(dest_a.ends_with("/vitest-1.json"));
        assert!(dest_b.ends_with("/vitest-1.json"));
        let positive = report_json(3, 0, 0, 0);
        std::fs::write(tmp.path().join(&dest_a), &positive).unwrap();
        let exit_zero = result_with(0, "");
        let evidence_b = inv_b.acquire(&step, &exit_zero).unwrap();
        match evidence_b {
            OwnedEvidence::ReportJson {
                report, receipt, ..
            } => {
                assert_eq!(report, FileRead::Missing);
                assert_eq!(receipt, FileRead::Missing);
            }
            OwnedEvidence::Stdout(_) => panic!("unexpected stdout evidence"),
        }
        let evidence_a = inv_a.acquire(&step, &exit_zero).unwrap();
        match evidence_a {
            OwnedEvidence::ReportJson {
                report, receipt, ..
            } => {
                assert_eq!(report, FileRead::Bytes(positive.into_bytes()));
                assert_eq!(receipt, FileRead::Missing);
            }
            OwnedEvidence::Stdout(_) => panic!("unexpected stdout evidence"),
        }
        drop(inv_a);
        drop(inv_b);
        {
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut inv = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            std::fs::write(report_path(&inv, 1), report_json(3, 0, 0, 0)).unwrap();
            assert!(inv.prepare_step(&mut args, &step).is_err());
            let folder = inv.folder.clone();
            let _ = std::fs::remove_file(report_path(&inv, 1));
            drop(inv);
            assert!(!folder.exists());
        }
    }

    #[test]
    fn runner_evidence_delayed_writer_cannot_reach_a_later_step_or_invocation() {
        let tmp = tempfile::tempdir().unwrap();
        let release = &VITEST_RELEASES[1];
        let (mut args_one, step_one) = planned_step("src/a.js", release, 1);
        let (mut args_two, step_two) = planned_step("src/b.js", release, 2);
        let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        invocation.prepare_step(&mut args_one, &step_one).unwrap();
        invocation.prepare_step(&mut args_two, &step_two).unwrap();
        let token_one = invocation.tokens[0].1.clone();
        std::fs::write(
            receipt_path(&invocation, &token_one),
            good(&token_one, "5.1.2"),
        )
        .unwrap();
        std::fs::write(report_path(&invocation, 1), report_json(3, 0, 0, 0)).unwrap();
        let exit_zero = result_with(0, "");
        let first = invocation.acquire(&step_one, &exit_zero).unwrap();
        match first {
            OwnedEvidence::ReportJson { report, .. } => {
                assert_eq!(
                    report,
                    FileRead::Bytes(report_json(3, 0, 0, 0).into_bytes())
                );
            }
            OwnedEvidence::Stdout(_) => panic!("unexpected stdout evidence"),
        }
        assert!(!report_path(&invocation, 1).exists());
        let late = report_json(9, 0, 0, 0);
        std::fs::write(report_path(&invocation, 1), &late).unwrap();
        let second = invocation.acquire(&step_two, &exit_zero).unwrap();
        match second {
            OwnedEvidence::ReportJson {
                report, receipt, ..
            } => {
                assert_eq!(report, FileRead::Missing);
                assert_eq!(receipt, FileRead::Missing);
            }
            OwnedEvidence::Stdout(_) => panic!("unexpected stdout evidence"),
        }
        assert!(report_path(&invocation, 1).is_file());
        let folder = invocation.folder.clone();
        let rel = invocation.rel.clone();
        drop(invocation);
        assert!(!folder.exists());
        let old_path = tmp.path().join(&rel);
        std::fs::create_dir_all(&old_path).unwrap();
        std::fs::write(old_path.join("vitest-1.json"), report_json(5, 0, 0, 0)).unwrap();
        let (mut args_new, step_new) = planned_step("src/a.js", release, 1);
        let mut fresh = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        fresh.prepare_step(&mut args_new, &step_new).unwrap();
        let fresh_evidence = fresh.acquire(&step_new, &exit_zero).unwrap();
        match fresh_evidence {
            OwnedEvidence::ReportJson { report, .. } => {
                assert_eq!(report, FileRead::Missing);
            }
            OwnedEvidence::Stdout(_) => panic!("unexpected stdout evidence"),
        }
        assert!(old_path.join("vitest-1.json").is_file());
        drop(fresh);
        let template_dir = tmp.path().join(REPORT_DIR);
        std::fs::create_dir_all(&template_dir).unwrap();
        let template_file = template_dir.join("vitest-1.json");
        let planted = report_json(7, 0, 0, 0);
        std::fs::write(&template_file, &planted).unwrap();
        let (mut args_planted, step_planted) = planned_step("src/a.js", release, 1);
        let mut planted_invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        planted_invocation
            .prepare_step(&mut args_planted, &step_planted)
            .unwrap();
        let planted_token = planted_invocation.tokens[0].1.clone();
        std::fs::write(
            receipt_path(&planted_invocation, &planted_token),
            good(&planted_token, "5.1.2"),
        )
        .unwrap();
        let planted_evidence = planted_invocation
            .acquire(&step_planted, &exit_zero)
            .unwrap();
        match planted_evidence {
            OwnedEvidence::ReportJson { report, .. } => {
                assert_eq!(report, FileRead::Missing);
            }
            OwnedEvidence::Stdout(_) => panic!("unexpected stdout evidence"),
        }
        drop(planted_invocation);
        assert_eq!(std::fs::read(&template_file).unwrap(), planted.into_bytes());
    }

    #[test]
    fn runner_evidence_cleanup_revalidates_and_abandons_on_doubt() {
        let release = &VITEST_RELEASES[1];
        let exit_zero = result_with(0, "");
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            invocation.prepare_step(&mut args, &step).unwrap();
            let token = invocation.tokens[0].1.clone();
            std::fs::write(report_path(&invocation, 1), report_json(3, 0, 0, 0)).unwrap();
            std::fs::write(receipt_path(&invocation, &token), good(&token, "5.1.2")).unwrap();
            let sibling = tmp.path().join(REPORT_DIR).join("sibling");
            std::fs::create_dir_all(&sibling).unwrap();
            std::fs::write(sibling.join("vitest-1.json"), "sibling").unwrap();
            let template = tmp.path().join(REPORT_DIR).join("vitest-1.json");
            std::fs::write(&template, "template").unwrap();
            invocation.discard_step_report(&step);
            assert!(!report_path(&invocation, 1).exists());
            assert!(!receipt_path(&invocation, &token).exists());
            assert!(module_path(&invocation, &token).is_file());
            assert_eq!(
                std::fs::read_to_string(sibling.join("vitest-1.json")).unwrap(),
                "sibling"
            );
            assert_eq!(std::fs::read_to_string(&template).unwrap(), "template");
            drop(invocation);
            assert!(sibling.join("vitest-1.json").is_file());
            assert!(template.is_file());
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            invocation.prepare_step(&mut args, &step).unwrap();
            let token = invocation.tokens[0].1.clone();
            let extra = invocation.folder.join("extra.txt");
            std::fs::write(&extra, "extra").unwrap();
            let folder = invocation.folder.clone();
            drop(invocation);
            assert!(folder.exists());
            assert!(extra.is_file());
            assert!(!module_path_in(&folder, &token).exists());
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let real = tmp.path().join("real");
            std::fs::create_dir(&real).unwrap();
            let canonical_root = std::fs::canonicalize(tmp.path()).unwrap();
            assert!(
                verify_created_folder(
                    &real,
                    &canonical_root,
                    ".ledgerful/tmp/runner-reports/wrong"
                )
                .is_err()
            );
            assert!(real.exists());
        }
        {
            let parent = tempfile::tempdir().unwrap();
            let a = parent.path().join("a");
            let b = parent.path().join("b");
            let id = "fixed-id";
            let rel = format!(".ledgerful/tmp/runner-reports/{id}");
            let a_folder = a.join(&rel);
            let b_folder = b.join(&rel);
            std::fs::create_dir_all(&a_folder).unwrap();
            std::fs::create_dir_all(&b_folder).unwrap();
            let canonical_a = std::fs::canonicalize(&a).unwrap();
            assert!(verify_created_folder(&a_folder, &canonical_a, &rel).is_ok());
            let a_tmp = a.join(".ledgerful").join("tmp");
            let b_tmp = b.join(".ledgerful").join("tmp");
            std::fs::remove_dir_all(&a_tmp).unwrap();
            make_dir_link(&a_tmp, &b_tmp);
            assert!(verify_created_folder(&a_folder, &canonical_a, &rel).is_err());
            assert!(b_folder.is_dir());
            remove_dir_link(&a_tmp);
            assert!(b_folder.is_dir());
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let (_args, step) = planned_step("src/a.js", release, 1);
            let invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("keep.txt"), "keep").unwrap();
            std::fs::write(
                outside.path().join("vitest-1.json"),
                report_json(9, 0, 0, 0),
            )
            .unwrap();
            let link_path = tmp.path().join(&invocation.rel);
            std::fs::remove_dir(&link_path).unwrap();
            make_dir_link(&link_path, outside.path());
            let err = invocation.acquire(&step, &exit_zero).unwrap_err();
            assert_eq!(
                err,
                format!(
                    "the test report folder {}/vitest-1.json changed while Vitest ran",
                    invocation.rel
                )
            );
            assert!(invocation.abandoned.get());
            invocation.discard_step_report(&step);
            drop(invocation);
            assert_eq!(
                std::fs::read_to_string(outside.path().join("keep.txt")).unwrap(),
                "keep"
            );
            assert_eq!(
                std::fs::read_to_string(outside.path().join("vitest-1.json")).unwrap(),
                report_json(9, 0, 0, 0)
            );
            remove_dir_link(&link_path);
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let (_args, step) = planned_step("src/a.js", release, 1);
            let invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("keep.txt"), "keep").unwrap();
            std::fs::remove_dir(&invocation.folder).unwrap();
            let reports_parent = tmp.path().join(REPORT_DIR);
            std::fs::remove_dir(&reports_parent).unwrap();
            make_dir_link(&reports_parent, outside.path());
            let err = invocation.acquire(&step, &exit_zero).unwrap_err();
            assert_eq!(
                err,
                format!(
                    "the test report folder {}/vitest-1.json changed while Vitest ran",
                    invocation.rel
                )
            );
            assert!(invocation.abandoned.get());
            invocation.discard_step_report(&step);
            drop(invocation);
            assert_eq!(
                std::fs::read_to_string(outside.path().join("keep.txt")).unwrap(),
                "keep"
            );
            remove_dir_link(&reports_parent);
        }
        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            invocation.prepare_step(&mut args, &step).unwrap();
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("target.json");
            let body = report_json(4, 0, 0, 0);
            std::fs::write(&target, &body).unwrap();
            let token = invocation.tokens[0].1.clone();
            std::fs::write(receipt_path(&invocation, &token), good(&token, "5.1.2")).unwrap();
            std::os::unix::fs::symlink(&target, report_path(&invocation, 1)).unwrap();
            let mut result = result_with(0, "old\n");
            assert!(finish_step(&step, &invocation, &mut result).is_none());
            assert_eq!(result.exit_code, 125);
            assert!(
                result.stderr.starts_with(&format!(
                    "Could not verify: Vitest's test report at {}/vitest-1.json could not be read. The step cannot be counted as a pass.",
                    invocation.rel
                )),
                "{}",
                result.stderr
            );
            assert_eq!(std::fs::read(&target).unwrap(), body.into_bytes());
            drop(invocation);
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            std::fs::remove_dir(&invocation.folder).unwrap();
            let reports_parent = tmp.path().join(REPORT_DIR);
            std::fs::remove_dir(&reports_parent).unwrap();
            let tmp_dir = tmp.path().join(".ledgerful").join("tmp");
            std::fs::remove_dir(&tmp_dir).unwrap();
            std::fs::write(&tmp_dir, "file").unwrap();
            assert!(!invocation.revalidate_chain());
            drop(invocation);
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            invocation.prepare_step(&mut args, &step).unwrap();
            let token = invocation.tokens[0].1.clone();
            let module_name = format!("{REPORTER_FILE_PREFIX}{token}.mjs");
            let module = invocation.folder.join(&module_name);
            let moved_name = format!("{}.moved", invocation.rel.rsplit('/').next().unwrap());
            let moved = invocation.folder.with_file_name(moved_name);
            std::fs::rename(&invocation.folder, &moved).unwrap();
            std::fs::create_dir(&invocation.folder).unwrap();
            let foreign = report_path(&invocation, 1);
            std::fs::write(&foreign, report_json(9, 0, 0, 0)).unwrap();
            let err = invocation.acquire(&step, &exit_zero).unwrap_err();
            assert_eq!(
                err,
                format!(
                    "the test report folder {}/vitest-1.json changed while Vitest ran",
                    invocation.rel
                )
            );
            assert!(invocation.abandoned.get());
            invocation.discard_step_report(&step);
            drop(invocation);
            assert_eq!(
                std::fs::read(&foreign).unwrap(),
                report_json(9, 0, 0, 0).into_bytes()
            );
            assert!(moved.is_dir());
            assert!(moved.join(&module_name).is_file());
            assert!(!module.exists());
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            invocation.prepare_step(&mut args, &step).unwrap();
            let id = invocation.rel.rsplit('/').next().unwrap().to_string();
            let reports_parent = tmp.path().join(REPORT_DIR);
            let moved_parent = tmp
                .path()
                .join(".ledgerful")
                .join("tmp")
                .join("runner-reports.moved");
            std::fs::rename(&reports_parent, &moved_parent).unwrap();
            std::fs::create_dir(&reports_parent).unwrap();
            let recreated = reports_parent.join(&id);
            std::fs::create_dir(&recreated).unwrap();
            let foreign = recreated.join("vitest-1.json");
            std::fs::write(&foreign, report_json(8, 0, 0, 0)).unwrap();
            let err = invocation.acquire(&step, &exit_zero).unwrap_err();
            assert_eq!(
                err,
                format!(
                    "the test report folder {}/vitest-1.json changed while Vitest ran",
                    invocation.rel
                )
            );
            assert!(invocation.abandoned.get());
            invocation.discard_step_report(&step);
            drop(invocation);
            assert_eq!(
                std::fs::read(&foreign).unwrap(),
                report_json(8, 0, 0, 0).into_bytes()
            );
            assert!(moved_parent.is_dir());
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let (mut args, step) = planned_step("src/a.js", release, 1);
            let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            let before = report_folder_identity(&invocation.folder).unwrap();
            assert_eq!(before, invocation.identity);
            invocation.prepare_step(&mut args, &step).unwrap();
            assert_eq!(report_folder_identity(&invocation.folder).unwrap(), before);
            let token = invocation.tokens[0].1.clone();
            std::fs::write(receipt_path(&invocation, &token), good(&token, "5.1.2")).unwrap();
            std::fs::write(report_path(&invocation, 1), report_json(3, 0, 0, 0)).unwrap();
            let evidence = invocation.acquire(&step, &exit_zero).unwrap();
            match evidence {
                OwnedEvidence::ReportJson { report, .. } => {
                    assert!(matches!(report, FileRead::Bytes(_)));
                }
                OwnedEvidence::Stdout(_) => panic!("unexpected stdout evidence"),
            }
            assert_eq!(report_folder_identity(&invocation.folder).unwrap(), before);
            drop(invocation);
        }
    }

    #[test]
    fn runner_evidence_invocation_rejects_moved_parent() {
        let parent = tempfile::tempdir().unwrap();
        let a = parent.path().join("a");
        let b = parent.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.join(".ledgerful")).unwrap();
        let release = &VITEST_RELEASES[1];
        let (mut args, step) = planned_step("src/a.js", release, 1);
        let mut invocation = ReportInvocation::create(&a, &a).unwrap();
        invocation.prepare_step(&mut args, &step).unwrap();
        let token = invocation.tokens[0].1.clone();
        let rel = invocation.rel.clone();
        let module_name = format!("{REPORTER_FILE_PREFIX}{token}.mjs");
        let a_tmp = a.join(".ledgerful").join("tmp");
        let b_tmp = b.join(".ledgerful").join("tmp");
        std::fs::rename(&a_tmp, &b_tmp).unwrap();
        make_dir_link(&a_tmp, &b_tmp);
        assert!(!invocation.revalidate_chain());
        let b_folder = b.join(&rel);
        let b_module = b_folder.join(&module_name);
        assert!(b_module.is_file());
        drop(invocation);
        assert!(b_folder.is_dir());
        assert!(b_module.is_file());
        remove_dir_link(&a_tmp);
    }

    fn module_path_in(folder: &Path, token: &str) -> PathBuf {
        folder.join(format!("{REPORTER_FILE_PREFIX}{token}.mjs"))
    }

    fn vitest_bare_vt1() -> String {
        "Vitest is not installed in node_modules at the repository root (node_modules/vitest/package.json must name vitest and give a version written MAJOR.MINOR.PATCH such as 5.1.2, and node_modules/vitest/vitest.mjs must exist), so fast scope cannot start it (install the project's dependencies)".to_string()
    }

    fn install_fixture(version: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("node_modules").join("vitest");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("package.json"),
            format!("{{\"name\":\"vitest\",\"version\":\"{version}\"}}\n"),
        )
        .unwrap();
        std::fs::write(folder.join("vitest.mjs"), "// x\n").unwrap();
        tmp
    }

    fn root_of(tmp: &tempfile::TempDir) -> PathBuf {
        dunce::canonicalize(tmp.path()).unwrap()
    }

    #[test]
    fn runner_evidence_preflight_and_pre_spawn_checks_table() {
        let release_5 = &VITEST_RELEASES[1];
        let release_4 = &VITEST_RELEASES[0];
        let valid_args = args_for("src/a.js", release_5, 1);
        let malformed_args: Vec<String> = vec![
            VITEST_ENTRY.to_string(),
            "related".to_string(),
            "src/a.js".to_string(),
            "--run".to_string(),
        ];
        let empty: &[(&str, &str, &[String])] = &[];
        assert!(preflight_runner_steps(empty).unwrap().is_empty());
        let one = [("valid one", "node", valid_args.as_slice())];
        let kept = preflight_runner_steps(&one).unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].is_some());
        let unrelated_args = vec!["--test".to_string(), "src/a.test.js".to_string()];
        let unrelated = [("unrelated", "node", unrelated_args.as_slice())];
        let kept = preflight_runner_steps(&unrelated).unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].is_none());
        let valid_then_malformed = [
            ("valid first", "node", valid_args.as_slice()),
            ("bad second", "node", malformed_args.as_slice()),
        ];
        let err = preflight_runner_steps(&valid_then_malformed).unwrap_err();
        assert!(
            err.contains("refusing to start a malformed test-runner step ("),
            "{err}"
        );
        assert!(err.contains("bad second"), "{err}");
        assert!(!err.contains("valid first"), "{err}");
        let malformed_then_valid = [
            ("bad first", "node", malformed_args.as_slice()),
            ("valid second", "node", valid_args.as_slice()),
        ];
        let err = preflight_runner_steps(&malformed_then_valid).unwrap_err();
        assert!(
            err.contains("refusing to start a malformed test-runner step ("),
            "{err}"
        );
        assert!(err.contains("bad first"), "{err}");
        let args_second = args_for("src/b.js", release_5, 1);
        let duplicate = [
            ("first duplicate", "node", valid_args.as_slice()),
            ("second duplicate", "node", args_second.as_slice()),
        ];
        let err = preflight_runner_steps(&duplicate).unwrap_err();
        assert!(
            err.contains("two steps would write the same test report (vitest-1)"),
            "{err}"
        );
        let args_two = args_for("src/b.js", release_5, 2);
        let distinct = [
            ("first distinct", "node", valid_args.as_slice()),
            ("second distinct", "node", args_two.as_slice()),
        ];
        let kept = preflight_runner_steps(&distinct).unwrap();
        assert_eq!(kept.len(), 2);
        assert!(kept[0].is_some() && kept[1].is_some());
        let mixed = [
            ("unrelated before", "node", unrelated_args.as_slice()),
            ("bad among unrelated", "node", malformed_args.as_slice()),
            ("unrelated after", "node", unrelated_args.as_slice()),
        ];
        assert!(preflight_runner_steps(&mixed).is_err());
        // Any node command but the planned kinds is refused.
        for command in [
            "-- node_modules/vitest/vitest.mjs related src/a.js",
            "--no-warnings node_modules/vitest/vitest.mjs related src/a.js",
            "-- node_modules/vitest/./vitest.mjs related src/a.js",
            "-- node_modules/vitest./vitest.mjs related src/a.js",
            "-- C:node_modules/vitest/vitest.mjs related src/a.js",
            "-- ./vitest.mjs related src/a.js",
            "node_modules/ava/entrypoints/cli.mjs",
            "",
        ] {
            let args: Vec<String> = command.split_whitespace().map(String::from).collect();
            for node in ["node", "Node.exe", "/usr/bin/node"] {
                let err = preflight_runner_steps(&[(command, node, args.as_slice())]).unwrap_err();
                assert!(
                    err.contains("(not a planned node command)"),
                    "{command}: {err}"
                );
            }
        }
        // The files of `node --test` and the commands of other programs may
        // have any name.
        for (program, command) in [
            ("node", "--test test/node_modules/vitest/vitest.mjs"),
            ("go", "test ./fixtures/node_modules/vitest/parser.js"),
            ("deno", "fmt --check tests/node_modules/vitest/a.test.js"),
            ("deno", "test --cached-only node_modules/vitest/vitest.mjs"),
            ("cargo", "test"),
        ] {
            let args: Vec<String> = command.split_whitespace().map(String::from).collect();
            let kept = preflight_runner_steps(&[(command, program, args.as_slice())]).unwrap();
            assert!(kept[0].is_none(), "{program} {command}");
        }
        assert_eq!(parse_version("5.1.2"), Some((5, 1, 2)));
        assert_eq!(parse_version("4.1.12"), Some((4, 1, 12)));
        assert_eq!(parse_version("999999999.0.0"), Some((999999999, 0, 0)));
        for bad in [
            "1000000000.0.0",
            "5.1",
            "5.1.2.1",
            "05.1.2",
            "5.01.2",
            "v5.1.2",
            "5.1.2-rc.1",
            " 5.1.2",
            "",
        ] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
        {
            let tmp = tempfile::tempdir().unwrap();
            let root = root_of(&tmp);
            assert_eq!(read_vitest_install(&root).unwrap_err(), vitest_bare_vt1());
        }
        for (index, version) in [(1usize, "5.1.2"), (0usize, "4.1.12")] {
            let tmp = install_fixture(version);
            let root = root_of(&tmp);
            let release = read_vitest_install(&root).unwrap();
            assert_eq!(release.version, VITEST_RELEASES[index].version);
            assert!(std::ptr::eq(release, &VITEST_RELEASES[index]));
        }
        {
            let tmp = install_fixture("5.1.3");
            let root = root_of(&tmp);
            assert_eq!(
                read_vitest_install(&root).unwrap_err(),
                "the installed Vitest is 5.1.3; fast scope plans only these Vitest releases: 4.1.12, 5.1.2"
            );
        }
        {
            let tmp = install_fixture("5.1.2");
            std::fs::remove_file(
                tmp.path()
                    .join("node_modules")
                    .join("vitest")
                    .join("vitest.mjs"),
            )
            .unwrap();
            let root = root_of(&tmp);
            assert_eq!(read_vitest_install(&root).unwrap_err(), vitest_bare_vt1());
        }
        let prefix = "refusing to start Vitest: the project changed after planning, ";
        let (_, step_5) = planned_step("src/a.js", release_5, 1);
        let (_, step_4) = planned_step("src/a.js", release_4, 1);
        {
            let tmp = install_fixture("5.1.2");
            let root = root_of(&tmp);
            assert_eq!(recheck_before_spawn(&step_5, &root, &root), Ok(()));
            std::fs::write(root.join("vitest.config.ts"), "export default {};\n").unwrap();
            assert_eq!(recheck_before_spawn(&step_5, &root, &root), Ok(()));
            std::fs::write(
                root.join("vitest.config.ts"),
                "export default { test: { mergeReports: \"blobs\" } };\n",
            )
            .unwrap();
            let err = recheck_before_spawn(&step_5, &root, &root).unwrap_err();
            assert_eq!(
                err,
                format!(
                    "{prefix}the Vitest settings file vitest.config.ts mentions `mergeReports`, a setting that makes Vitest replay saved results instead of running tests, so fast scope cannot show that any test ran; use the full check with verify.mode = \"explicit\" and your own [[verify.steps]] instead"
                )
            );
        }
        {
            let tmp = install_fixture("5.1.2");
            let root = root_of(&tmp);
            std::fs::write(root.join("vitest.config.js"), vec![0xffu8, 0xfe]).unwrap();
            let err = recheck_before_spawn(&step_5, &root, &root).unwrap_err();
            assert!(err.starts_with(prefix), "{err}");
            assert!(
                err.contains("the Vitest settings file vitest.config.js could not be read as UTF-8 text of at most 1 MiB"),
                "{err}"
            );
        }
        {
            let tmp = install_fixture("5.1.2");
            let root = root_of(&tmp);
            std::fs::write(
                root.join("node_modules")
                    .join("vitest")
                    .join("package.json"),
                "{\"name\":\"vitest\",\"version\":\"4.1.12\"}\n",
            )
            .unwrap();
            let err = recheck_before_spawn(&step_5, &root, &root).unwrap_err();
            assert_eq!(
                err,
                format!("{prefix}the installed Vitest is 4.1.12; this step was planned for 5.1.2")
            );
        }
        {
            let tmp = install_fixture("4.1.12");
            let root = root_of(&tmp);
            std::fs::write(root.join("vitest.config.ts"), "export default {};\n").unwrap();
            assert_eq!(recheck_before_spawn(&step_4, &root, &root), Ok(()));
            std::fs::write(
                root.join("node_modules")
                    .join("vitest")
                    .join("package.json"),
                "{\"name\":\"vitest\",\"version\":\"5.1.2\"}\n",
            )
            .unwrap();
            let err = recheck_before_spawn(&step_4, &root, &root).unwrap_err();
            assert!(err.starts_with(prefix), "{err}");
            assert!(
                err.contains("the installed Vitest is 5.1.2; this step was planned for 4.1.12"),
                "{err}"
            );
        }
        {
            let tmp = install_fixture("5.1.2");
            let root = root_of(&tmp);
            let sub = root.join("sub");
            std::fs::create_dir(&sub).unwrap();
            let err = recheck_before_spawn(&step_5, &root, &sub).unwrap_err();
            assert!(err.contains("not from the repository root"), "{err}");
        }
    }

    #[test]
    fn runner_evidence_receipt_and_reporter_text_table() {
        use sha2::{Digest, Sha256};
        let text = VITEST_RECEIPT_REPORTER;
        assert_eq!(text.len(), 2043);
        let mut hasher = Sha256::new();
        hasher.update(text.as_bytes());
        assert_eq!(
            hex::encode(hasher.finalize()),
            "3e2f8c2eeba597c47d0f52f1feae0e90367138446aa4678ec675c49e5e5baf7b"
        );
        assert_eq!(text.lines().count(), 47);
        assert!(text.is_ascii());
        assert!(!text.contains('\r'));
        assert!(!text.contains('\t'));
        assert!(!text.contains('"'));
        assert!(text.ends_with('\n'));
        assert!(!text.ends_with("\n\n"));
        assert!(text.starts_with("// Ledgerful run receipt reporter."));
        assert!(text.contains("flag: 'wx'"));
        for needle in [
            "http",
            "fetch",
            "child_process",
            "process.env",
            "require(",
            "eval(",
            "import(",
            "Function(",
        ] {
            assert!(!text.contains(needle), "{needle}");
        }
        let import_lines: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("import "))
            .collect();
        assert_eq!(
            import_lines,
            vec!["import fs from 'node:fs';", "import url from 'node:url';"]
        );
        let counting = "0123456789abcdef".repeat(2);
        let token = counting.as_str();
        let expect = expectation(token, "5.1.2");
        let body = good(token, "5.1.2");
        assert_eq!(vitest_receipt_check(body.as_bytes(), &expect), Ok(()));
        let bad_rows: Vec<(String, &str)> = vec![
            (String::new(), "empty"),
            ("{ not json".to_string(), "not json"),
            (body.replace("}\n", ",\"extra\":1}\n"), "unknown"),
            (
                body.replace(
                    "\"typecheck\":false",
                    "\"typecheck\":false,\"typecheck\":false",
                ),
                "repeated",
            ),
            (body.replace(",\"fsModuleCache\":false", ""), "missing"),
            (
                body.replace("\"typecheck\":false", "\"typecheck\":\"no\""),
                "wrong type",
            ),
            (body.replace("\"schema\":1", "\"schema\":2"), "schema"),
            (good("another", "5.1.2"), "foreign token"),
        ];
        for (candidate, label) in &bad_rows {
            assert_eq!(
                vitest_receipt_check(candidate.as_bytes(), &expect),
                Err(ParseFault::BadReceipt),
                "{label}"
            );
        }
        let base = body.trim_end().to_string();
        let oversize = format!("{base}{}", " ".repeat(4097 - base.len()));
        assert_eq!(oversize.len(), 4097);
        assert_eq!(
            vitest_receipt_check(oversize.as_bytes(), &expect),
            Err(ParseFault::BadReceipt)
        );
        assert_eq!(
            vitest_receipt_check(good(token, "4.1.12").as_bytes(), &expect),
            Err(ParseFault::WrongRelease("4.1.12".to_string()))
        );
        assert_eq!(
            vitest_receipt_check(good(token, "5.1.2-rc.1").as_bytes(), &expect),
            Err(ParseFault::WrongRelease("<unrecognised>".to_string()))
        );
        assert_eq!(
            vitest_receipt_check(good(token, "1000000000.0.0").as_bytes(), &expect),
            Err(ParseFault::WrongRelease("<unrecognised>".to_string()))
        );
        let configured = body.replace("\"configuredReplay\":false", "\"configuredReplay\":true");
        assert_eq!(
            vitest_receipt_check(configured.as_bytes(), &expect),
            Err(ParseFault::SavedResults {
                configured: true,
                state: false
            })
        );
        let state = body.replace("\"stateReplay\":false", "\"stateReplay\":true");
        assert_eq!(
            vitest_receipt_check(state.as_bytes(), &expect),
            Err(ParseFault::SavedResults {
                configured: false,
                state: true
            })
        );
        let both = configured.replace("\"stateReplay\":false", "\"stateReplay\":true");
        assert_eq!(
            vitest_receipt_check(both.as_bytes(), &expect),
            Err(ParseFault::SavedResults {
                configured: true,
                state: true
            })
        );
        let typecheck = body.replace("\"typecheck\":false", "\"typecheck\":true");
        assert_eq!(
            vitest_receipt_check(typecheck.as_bytes(), &expect),
            Err(ParseFault::TypeChecking)
        );
        let cache = body.replace("\"fsModuleCache\":false", "\"fsModuleCache\":true");
        assert_eq!(
            vitest_receipt_check(cache.as_bytes(), &expect),
            Err(ParseFault::FileModuleCache)
        );
        let replay_typecheck = configured.replace("\"typecheck\":false", "\"typecheck\":true");
        assert_eq!(
            vitest_receipt_check(replay_typecheck.as_bytes(), &expect),
            Err(ParseFault::SavedResults {
                configured: true,
                state: false
            })
        );
        let typecheck_cache =
            typecheck.replace("\"fsModuleCache\":false", "\"fsModuleCache\":true");
        assert_eq!(
            vitest_receipt_check(typecheck_cache.as_bytes(), &expect),
            Err(ParseFault::TypeChecking)
        );
        let wrong_release_replay = good(token, "4.1.12")
            .replace("\"configuredReplay\":false", "\"configuredReplay\":true");
        assert_eq!(
            vitest_receipt_check(wrong_release_replay.as_bytes(), &expect),
            Err(ParseFault::WrongRelease("4.1.12".to_string()))
        );
        let bad_token_wrong_release = good("other", "4.1.12");
        assert_eq!(
            vitest_receipt_check(bad_token_wrong_release.as_bytes(), &expect),
            Err(ParseFault::BadReceipt)
        );
        let missing_receipt = FileRead::Missing;
        let missing_report = FileRead::Missing;
        assert_eq!(
            parse_parts(&missing_report, &missing_receipt, &expect),
            Err(ParseFault::NoReceipt)
        );
    }

    // ---- 0702: Mocha evidence tests ----

    const MOCHA_PLANNED: &str = "node_modules/mocha/bin/mocha.js --forbid-only --fail-zero --no-watch --no-dry-run --no-delay --no-invert --reporter=min";
    const MOCHA_CLEAR: &str = "\u{1b}[2J\u{1b}[1;3H";

    fn mocha_words(command: &str) -> Vec<String> {
        command.split_whitespace().map(String::from).collect()
    }

    fn mocha_planned_step(files: &str) -> RunnerStep {
        match recognise(&mocha_words(&format!("{MOCHA_PLANNED} {files}"))) {
            RunnerRecognition::Runner(step) => step,
            other => {
                panic!("the planned Mocha command must be recognised as a runner, got {other:?}")
            }
        }
    }

    #[test]
    fn runner_evidence_mocha_recognition_table() {
        for files in ["test/a.test.js", "src/b.test.js test/a.test.js"] {
            let step = mocha_planned_step(files);
            assert_eq!(step.kind.display, "Mocha", "{files}");
            assert_eq!(step.source, EvidenceSource::CapturedStdout, "{files}");
            assert!(step.kind.reporter_source.is_none(), "{files}");
        }
        let kinds: Vec<&str> = RUNNER_KINDS.iter().map(|kind| kind.display).collect();
        assert_eq!(kinds, ["Vitest", "Mocha", "Jest"]);
        let flags = "--forbid-only --fail-zero --no-watch --no-dry-run --no-delay --no-invert --reporter=min";
        let entry = "node_modules/mocha/bin/mocha.js";
        let malformed = [
            format!("node_modules\\mocha\\bin\\mocha.js {flags} test/a.test.js"),
            format!("./{entry} {flags} test/a.test.js"),
            format!("node_modules/mocha/bin/_mocha {flags} test/a.test.js"),
            format!("Node_Modules/Mocha/bin/mocha.js {flags} test/a.test.js"),
            format!(
                "{entry} --forbid-only --fail-zero --no-watch --no-dry-run --no-delay --reporter=min test/a.test.js"
            ),
            format!(
                "{entry} --fail-zero --forbid-only --no-watch --no-dry-run --no-delay --no-invert --reporter=min test/a.test.js"
            ),
            format!("{entry} --forbid-only {flags} test/a.test.js"),
            format!("{entry} {flags} --bail test/a.test.js"),
            format!("{entry} {flags} test/a.test.js --bail"),
            format!("{entry} {flags}"),
            entry.to_string(),
            format!("{entry} {flags} /tmp/a.test.js"),
            format!("{entry} {flags} C:/tmp/a.test.js"),
            format!("{entry} {flags} ../a.test.js"),
            format!("{entry} {flags} test/../a.test.js"),
            format!("{entry} {flags} ./test/a.test.js"),
            format!("{entry} {flags} test//a.test.js"),
            format!("{entry} {flags} test\\a.test.js"),
            format!("{entry} {flags} -a.test.js"),
            format!("{entry} {flags} test/-a.test.js"),
            format!("{entry} {flags} test/*.test.js"),
            format!("{entry} {flags} test/a.test.js test/[b].test.js"),
        ];
        for command in &malformed {
            let args = mocha_words(command);
            assert!(
                matches!(recognise(&args), RunnerRecognition::Malformed(_)),
                "{command}: {:?}",
                recognise(&args)
            );
            let err =
                preflight_runner_steps(&[(command.as_str(), "node", args.as_slice())]).unwrap_err();
            assert!(
                err.starts_with("refusing to start a malformed test-runner step ("),
                "{command}: {err}"
            );
        }
        let mut empty_path = mocha_words(&format!("{entry} {flags}"));
        empty_path.push(String::new());
        assert!(matches!(
            recognise(&empty_path),
            RunnerRecognition::Malformed(_)
        ));
        let late = mocha_words(&format!("--no-warnings {entry} {flags} test/a.test.js"));
        let err = preflight_runner_steps(&[("late entry", "node", late.as_slice())]).unwrap_err();
        assert!(err.contains("(not a planned node command)"), "{err}");

        let node_test = mocha_words("--test src/a.test.js");
        let planned = mocha_words(&format!("{MOCHA_PLANNED} test/a.test.js"));
        let kept = preflight_runner_steps(&[
            ("node test", "node", node_test.as_slice()),
            ("another program", "git", planned.as_slice()),
        ])
        .unwrap();
        assert!(kept.iter().all(Option::is_none), "{kept:?}");

        let vitest = args_for("src/a.js", &VITEST_RELEASES[1], 1);
        let kept = preflight_runner_steps(&[
            ("mocha", "node", planned.as_slice()),
            ("vitest", "node", vitest.as_slice()),
            ("mocha again", "node", planned.as_slice()),
        ])
        .unwrap();
        let shown: Vec<&str> = kept
            .iter()
            .map(|step| step.as_ref().map_or("none", |step| step.kind.display))
            .collect();
        assert_eq!(shown, ["Mocha", "Vitest", "Mocha"]);

        // Nothing is added to the command and no file is written for the step.
        let tmp = tempfile::tempdir().unwrap();
        let mut invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
        let step = mocha_planned_step("test/a.test.js");
        let mut args = planned.clone();
        invocation.prepare_step(&mut args, &step).unwrap();
        assert_eq!(args, planned);
        assert!(
            std::fs::read_dir(&invocation.folder)
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn runner_evidence_mocha_summary_table() {
        let step = mocha_planned_step("test/a.test.js");
        let tmp = tempfile::tempdir().unwrap();
        let run = |stdout: &str, exit_code: i32, truncated: bool| {
            let mut result = result_with(exit_code, "old\n");
            result.stdout = stdout.to_string();
            result.truncated = truncated;
            let invocation = ReportInvocation::create(tmp.path(), tmp.path()).unwrap();
            let observation = finish_step(&step, &invocation, &mut result);
            assert_eq!(result.stdout, stdout, "the captured output stays as it was");
            (observation, result)
        };
        let max = u64::MAX;
        for (label, stdout, passed, pending) in [
            (
                "one passing",
                format!("LOADED test/a.test.js\n{MOCHA_CLEAR}RAN a one\n\n  1 passing (3ms)\n\n"),
                1,
                0,
            ),
            (
                "passing and pending",
                format!("{MOCHA_CLEAR}\n  2 passing (5ms)\n  1 pending\n\n"),
                2,
                1,
            ),
            (
                "zero failing is no failure",
                "\n  2 passing (5ms)\n  0 failing\n".to_string(),
                2,
                0,
            ),
            (
                "windows line ends",
                format!("{MOCHA_CLEAR}\r\n  2 passing (5ms)\r\n  1 pending\r\n\r\n"),
                2,
                1,
            ),
            (
                "colours",
                format!(
                    "{MOCHA_CLEAR}\n\u{1b}[92m \u{1b}[0m\u{1b}[32m 2 passing\u{1b}[0m\u{1b}[90m (5ms)\u{1b}[0m\n\u{1b}[36m \u{1b}[0m\u{1b}[36m 1 pending\u{1b}[0m\n"
                ),
                2,
                1,
            ),
            ("seconds", "\n  1 passing (2s)\n".to_string(), 1, 0),
            ("minutes", "\n  1 passing (1m)\n".to_string(), 1, 0),
            ("hours", "\n  1 passing (1h)\n".to_string(), 1, 0),
            ("days", "\n  1 passing (1d)\n".to_string(), 1, 0),
            (
                "largest number",
                format!("\n  {max} passing (3ms)\n"),
                max,
                0,
            ),
            (
                "output right before the summary",
                format!("{MOCHA_CLEAR}RAN a one\n  1 passing (3ms)\n"),
                1,
                0,
            ),
            (
                "summary without a last line end",
                "\n  1 passing (3ms)".to_string(),
                1,
                0,
            ),
            (
                "output that only resembles a count",
                "passing 3\n3passing\n3 passings\n\n  1 passing (3ms)\n".to_string(),
                1,
                0,
            ),
            (
                "a sentence right after the clear-screen",
                format!("{MOCHA_CLEAR}3 pending invoices\n\n  1 passing (3ms)\n\n"),
                1,
                0,
            ),
            (
                "sentences before and after the summary",
                "2 failing sensors\n  4 passing grades\n\n  1 passing (3ms)\n  2 pending\n\n  3 pending invoices\n"
                    .to_string(),
                1,
                2,
            ),
            (
                "punctuation after the word",
                format!(
                    "{MOCHA_CLEAR}3 pending, 7 paid\n  3 pending: invoices\n\n  1 passing (3ms)\n\n3 pending (of 10 invoices)\n2 failing.\n2 failing (15ms)\n"
                ),
                1,
                0,
            ),
            (
                "a queue status with a time",
                format!("{MOCHA_CLEAR}3 pending (2s)\n\n  1 passing (3ms)\n"),
                1,
                0,
            ),
            (
                "blanks after the word",
                "3 pending  invoices\n4 passing\tgrades\n\n  1 passing (3ms)\n\n  3 failing  sensors\n"
                    .to_string(),
                1,
                0,
            ),
            (
                "a number directly below the summary",
                "\n  1 passing (3ms)\n  3 people\n  4) d\n".to_string(),
                1,
                0,
            ),
            (
                "a sentence directly below the summary",
                "\n  1 passing (3ms)\n3 pending invoices\n".to_string(),
                1,
                0,
            ),
        ] {
            let (observation, result) = run(&stdout, 0, false);
            assert_eq!(result.exit_code, 0, "{label}: {}", result.stderr);
            assert_eq!(result.stderr, "old\n", "{label}");
            assert_eq!(
                observation.map(|seen| seen.counts),
                Some(TestCounts {
                    passed,
                    failed: 0,
                    pending,
                    todo: 0
                }),
                "{label}"
            );
        }

        let unread = "Mocha's test summary could not be read";
        let ambiguous = "Mocha's test summary is ambiguous";
        for (label, stdout, reason) in [
            (
                "zero passing",
                format!("{MOCHA_CLEAR}\n  0 passing (1ms)\n\n"),
                "Mocha ran no tests for this step (report: 0 passed, 0 failed, 0 skipped, 0 todo)",
            ),
            (
                "pending only",
                format!("{MOCHA_CLEAR}\n  0 passing (1ms)\n  2 pending\n\n"),
                "Mocha ran no tests for this step (report: 0 passed, 0 failed, 2 skipped, 0 todo)",
            ),
            (
                "failing on exit 0",
                format!(
                    "{MOCHA_CLEAR}\n  1 passing (4ms)\n  1 failing\n\n  1) e\n       e one:\n     Error: E-FAIL\n"
                ),
                "Mocha's test report lists 1 failed test(s) although Mocha exited 0",
            ),
            ("nothing at all", String::new(), unread),
            ("no summary", format!("{MOCHA_CLEAR}RAN a one\n"), unread),
            ("no passing line", "\n  1 pending\n".to_string(), unread),
            ("leading zero", "\n  01 passing (3ms)\n".to_string(), unread),
            (
                "too large",
                "\n  18446744073709551616 passing (3ms)\n".to_string(),
                unread,
            ),
            ("no duration", "\n  1 passing\n".to_string(), unread),
            (
                "unknown duration",
                "\n  1 passing (soon)\n".to_string(),
                unread,
            ),
            (
                "duration without digits",
                "\n  1 passing (ms)\n".to_string(),
                unread,
            ),
            ("one space", " 1 passing (3ms)\n".to_string(), unread),
            (
                "text after the pending count",
                "\n  1 passing (3ms)\n  1 pending now\n".to_string(),
                unread,
            ),
            (
                "a sentence with two blanks below the summary",
                "\n  1 passing (3ms)\n  3 pending invoices\n".to_string(),
                unread,
            ),
            (
                "two blanks inside the failing line",
                "\n  1 passing (3ms)\n  1  failing\n".to_string(),
                unread,
            ),
            (
                "no blank inside the failing line",
                "\n  1 passing (3ms)\n  1failing\n".to_string(),
                unread,
            ),
            (
                "the only summary is above the clear-screen",
                format!("  1 passing (3ms)\n\n{MOCHA_CLEAR}"),
                unread,
            ),
            (
                "cut-off failing line",
                "\n  1 passing (3ms)\n  1 fail".to_string(),
                unread,
            ),
            (
                "cut-off line below the pending count",
                "\n  1 passing (3ms)\n  1 pending\n  1 ".to_string(),
                unread,
            ),
            (
                "escape inside the line",
                "\n  1 \u{1b}[Kpassing (3ms)\n".to_string(),
                unread,
            ),
            (
                "escape after the line",
                "\n  1 passing (3ms)\u{1b}[K\n".to_string(),
                unread,
            ),
            (
                "escape inside the failing line",
                "\n  1 passing (3ms)\n  1 \u{1b}[Kfailing\n".to_string(),
                unread,
            ),
            (
                "another escape inside the failing line",
                "\n  1 passing (3ms)\n  1 \u{1b}[1~failing\n".to_string(),
                unread,
            ),
            (
                "two summaries",
                "\n  1 passing (3ms)\n\n  2 passing (3ms)\n".to_string(),
                ambiguous,
            ),
            (
                "second clear-screen",
                format!("{MOCHA_CLEAR}\n  1 passing (3ms)\n{MOCHA_CLEAR}\n  2 passing (3ms)\n"),
                ambiguous,
            ),
            (
                "a test prints a summary first",
                format!("{MOCHA_CLEAR}  5 passing (1ms)\nmore\n\n  1 passing (3ms)\n"),
                ambiguous,
            ),
            (
                "a test prints a failing count",
                "3 failing\n\n  1 passing (3ms)\n".to_string(),
                ambiguous,
            ),
            (
                "pending after failing",
                "\n  1 passing (3ms)\n  1 failing\n  1 pending\n".to_string(),
                ambiguous,
            ),
            (
                "a count apart from the summary",
                "\n  1 passing (3ms)\n\n  1 pending\n".to_string(),
                ambiguous,
            ),
        ] {
            let (observation, result) = run(&stdout, 0, false);
            assert!(observation.is_none(), "{label}: {observation:?}");
            assert_eq!(result.exit_code, 125, "{label}");
            assert_eq!(
                result.stderr,
                format!("Could not verify: {reason}. The step cannot be counted as a pass.\nold\n"),
                "{label}"
            );
        }

        let (observation, result) = run("\n  1 passing (3ms)\n", 0, true);
        assert!(observation.is_none());
        assert_eq!(result.exit_code, 125);
        assert_eq!(
            result.stderr,
            "Could not verify: Mocha's output was cut before its test summary. The step cannot be counted as a pass.\nold\n"
        );

        for code in [1, 7, 124, 125, 255] {
            for stdout in ["\n  1 passing (3ms)\n", ""] {
                let (observation, result) = run(stdout, code, false);
                assert!(observation.is_none(), "{code}");
                assert_eq!(result.exit_code, code);
                assert_eq!(result.stderr, "old\n", "{code}");
            }
        }
    }

    #[test]
    fn runner_evidence_mocha_recheck_table() {
        let step = mocha_planned_step("test/a.test.js");
        let project = || {
            let tmp = tempfile::tempdir().unwrap();
            let repo = tmp.path().join("repo");
            std::fs::create_dir_all(repo.join("node_modules/mocha/bin")).unwrap();
            std::fs::create_dir_all(repo.join("test")).unwrap();
            for (name, body) in [
                ("package.json", "{\"scripts\":{\"test\":\"mocha\"}}\n"),
                (
                    "node_modules/mocha/package.json",
                    "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
                ),
                ("node_modules/mocha/bin/mocha.js", "// x\n"),
                ("test/a.test.js", "// x\n"),
            ] {
                std::fs::write(repo.join(name), body).unwrap();
            }
            let root = dunce::canonicalize(&repo).unwrap();
            (tmp, root)
        };
        let settings = |list: &str| {
            format!(
                "the project has Mocha settings ({list}), which can add test files to, drop test files from or change the result of a run, so fast scope cannot tell which test files would run"
            )
        };
        let not_installed = "Mocha is not installed in node_modules at the repository root (node_modules/mocha/package.json must name mocha and give a version written MAJOR.MINOR.PATCH, and node_modules/mocha/bin/mocha.js must exist), so fast scope cannot start it (install the project's dependencies)";
        {
            let (_tmp, root) = project();
            assert_eq!(recheck_before_spawn(&step, &root, &root), Ok(()));
        }
        type Change = fn(&Path);
        let changes: [(&str, Change); 8] = [
            ("version", |root| {
                std::fs::write(
                    root.join("node_modules/mocha/package.json"),
                    "{\"name\":\"mocha\",\"version\":\"12.0.4\"}\n",
                )
                .unwrap();
            }),
            ("removed", |root| {
                std::fs::remove_dir_all(root.join("node_modules/mocha")).unwrap();
            }),
            ("root settings", |root| {
                std::fs::write(root.join(".mocharc.json"), "{}\n").unwrap();
            }),
            ("parent settings", |root| {
                std::fs::write(root.parent().unwrap().join(".mocharc.yml"), "x: 1\n").unwrap();
            }),
            ("other script", |root| {
                std::fs::write(
                    root.join("package.json"),
                    "{\"scripts\":{\"test\":\"mocha --recursive\"}}\n",
                )
                .unwrap();
            }),
            ("pretest", |root| {
                std::fs::write(
                    root.join("package.json"),
                    "{\"scripts\":{\"pretest\":\"node x.js\",\"test\":\"mocha\"}}\n",
                )
                .unwrap();
            }),
            ("posttest", |root| {
                std::fs::write(
                    root.join("package.json"),
                    "{\"scripts\":{\"posttest\":\"node x.js\",\"test\":\"mocha\"}}\n",
                )
                .unwrap();
            }),
            ("package key", |root| {
                std::fs::write(
                    root.join("package.json"),
                    "{\"scripts\":{\"test\":\"mocha\"},\"mocha\":{}}\n",
                )
                .unwrap();
            }),
        ];
        for (label, change) in changes {
            let (_tmp, root) = project();
            change(&root);
            let parent = root
                .parent()
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/");
            let reason = match label {
                "version" => "the installed Mocha is version 12.0.4; fast scope plans Mocha 11.0.0 to 12.0.3 only (four releases were tried, and other releases have not been checked)".to_string(),
                "removed" => not_installed.to_string(),
                "root settings" => settings(".mocharc.json"),
                "parent settings" => settings(&format!("{parent}/.mocharc.yml")),
                "other script" => {
                    "the `test` script of package.json is not exactly `mocha`".to_string()
                }
                "pretest" | "posttest" => "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `mocha` run would skip".to_string(),
                _ => settings("package.json (mocha key)"),
            };
            assert_eq!(
                recheck_before_spawn(&step, &root, &root),
                Err(format!(
                    "refusing to start Mocha: the project changed after planning, {reason}"
                )),
                "{label}"
            );
        }
        let (_tmp, root) = project();
        let launch = root.join("test");
        assert_eq!(
            recheck_before_spawn(&step, &root, &launch),
            Err(format!(
                "refusing to start Mocha: the project changed after planning, ledgerful verify is running from {}, not from the repository root {root}; fast scope starts Mocha in the folder it was launched from, so it plans Mocha only when launched from the repository root (run it from {root})",
                launch.display(),
                root = root.display()
            ))
        );
    }

    #[test]
    fn runner_evidence_mocha_settings_scan_stops_when_a_folder_cannot_be_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("up").join("repo");
        std::fs::create_dir_all(&folder).unwrap();
        let root = dunce::canonicalize(&folder).unwrap();
        let parent = root.parent().unwrap().to_path_buf();
        let shown = parent.display().to_string().replace('\\', "/");
        let denied = |path: &Path| {
            if path.parent() == Some(parent.as_path()) {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                entry_exists(path)
            }
        };
        assert_eq!(
            scan_mocha_settings(&root, &root, false, &denied),
            Err(format!(
                "fast scope could not check {shown} for Mocha settings, so it cannot tell which test files would run"
            ))
        );
        // Settings that were found are named, whatever else is unknown.
        assert_eq!(
            scan_mocha_settings(&root, &root, true, &denied),
            Err("the project has Mocha settings (package.json (mocha key)), which can add test files to, drop test files from or change the result of a run, so fast scope cannot tell which test files would run".to_string())
        );
        assert_eq!(
            scan_mocha_settings(&root, &root, false, &entry_exists),
            Ok(())
        );
    }

    // ---- 0700: Jest. The totals and status words are those of the reports of
    // trial 0c (28.0.0, 29.7.0 and 30.5.2); names and times are left out. ----

    const JEST_WORDS: &str = "node_modules/jest/bin/jest.js --ci --no-watchman --passWithNoTests=false --coverage=false --lastCommit=false --listTests=false --onlyFailures=false --watchAll=false --testNamePattern= --testFailureExitCode=1 --json --outputFile=.ledgerful/tmp/runner-reports/jest-1.json --findRelatedTests src/a.js";

    /// One report; each file is its status and the statuses of its tests. The
    /// totals are `[passed, failed, pending, todo]` and `[passed, failed, all]`.
    fn jest_report(tests: [u64; 4], suites: [u64; 3], files: &[(&str, &[&str])]) -> String {
        let listed: Vec<String> = files
            .iter()
            .map(|(status, results)| {
                let results: Vec<String> = results
                    .iter()
                    .map(|status| format!("{{\"status\":\"{status}\",\"title\":\"t\"}}"))
                    .collect();
                format!(
                    "{{\"assertionResults\":[{}],\"message\":\"\",\"name\":\"/x\",\"status\":\"{status}\"}}",
                    results.join(",")
                )
            })
            .collect();
        format!(
            "{{\"numFailedTestSuites\":{},\"numFailedTests\":{},\"numPassedTestSuites\":{},\"numPassedTests\":{},\"numPendingTestSuites\":0,\"numPendingTests\":{},\"numRuntimeErrorTestSuites\":0,\"numTodoTests\":{},\"numTotalTestSuites\":{},\"numTotalTests\":{},\"openHandles\":[],\"success\":true,\"testResults\":[{}],\"wasInterrupted\":false}}\n",
            suites[1],
            tests[1],
            suites[0],
            tests[0],
            tests[2],
            tests[3],
            suites[2],
            tests.iter().sum::<u64>(),
            listed.join(",")
        )
    }

    fn jest_counts_of(report: &str) -> Result<[u64; 4], ParseFault> {
        jest_counts(report.as_bytes())
            .map(|counts| [counts.passed, counts.failed, counts.pending, counts.todo])
    }

    #[test]
    fn runner_evidence_jest_recognition_table() {
        let words = mocha_words(JEST_WORDS);
        let RunnerRecognition::Runner(step) = recognise(&words) else {
            panic!("planned: {:?}", recognise(&words));
        };
        assert_eq!(step.kind.display, "Jest");
        assert_eq!(
            step.source,
            EvidenceSource::ReportFile {
                stem: "jest",
                ordinal: 1
            }
        );
        assert!(step.kind.reporter_source.is_none());
        assert_eq!(words, jest_arguments("src/a.js", 1));

        // Every argument matters: one missing, doubled or moved is refused.
        let mut wrong: Vec<Vec<String>> = Vec::new();
        for index in 1..words.len() {
            let mut missing = words.clone();
            missing.remove(index);
            wrong.push(missing);
            let mut doubled = words.clone();
            doubled.insert(index, words[index].clone());
            wrong.push(doubled);
            if index + 1 < words.len() {
                let mut moved = words.clone();
                moved.swap(index, index + 1);
                wrong.push(moved);
            }
        }
        for (from, to) in [
            ("--ci ", "--ci --bail "),
            (
                "node_modules/jest/bin/jest.js",
                "./node_modules/jest/bin/jest.js",
            ),
            (
                "node_modules/jest/bin/jest.js",
                "node_modules\\jest\\bin\\jest.js",
            ),
            (
                "node_modules/jest/bin/jest.js",
                "Node_Modules/Jest/bin/jest.js",
            ),
            ("jest-1.json", "jest-0.json"),
            ("jest-1.json", "jest-01.json"),
            ("jest-1.json", "vitest-1.json"),
            ("runner-reports/jest", "other/jest"),
            ("src/a.js", "../a.js"),
            ("src/a.js", "/tmp/a.js"),
            ("src/a.js", "src/$a.js"),
            ("src/a.js", "-a.js"),
            ("src/a.js", "src/a.js --watch"),
        ] {
            wrong.push(mocha_words(&JEST_WORDS.replacen(from, to, 1)));
        }
        for args in &wrong {
            assert!(
                matches!(recognise(args), RunnerRecognition::Malformed(_)),
                "{args:?}: {:?}",
                recognise(args)
            );
            let error = preflight_runner_steps(&[("jest", "node", args.as_slice())]).unwrap_err();
            assert!(
                error.starts_with("refusing to start a malformed test-runner step ("),
                "{error}"
            );
        }
        let other = JEST_WORDS.replace("node_modules/jest/", "node_modules/jest-cli/");
        assert!(matches!(
            recognise(&mocha_words(&other)),
            RunnerRecognition::Unrelated
        ));
    }

    /// Reports that five real Jest releases wrote in the 0700 trials, unchanged.
    #[test]
    fn runner_evidence_jest_observed_reports() {
        let mut releases = std::collections::BTreeMap::<String, usize>::new();
        for line in include_str!("../../tests/fixtures/jest_reports/observed.jsonl").lines() {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let text = |key: &str| row[key].as_str().unwrap().to_string();
            let (release, case, report) = (text("release"), text("case"), text("report"));
            let expected = match case.as_str() {
                "a" => Ok([1, 0, 0, 0]),
                "mix" => Ok([2, 0, 1, 1]),
                "only" => Ok([1, 0, 1, 0]),
                "d-skipped" => Ok([0, 0, 1, 1]),
                // The project rewrote the totals of a failing run; exit code 0.
                "trp-pass-f" => Err(ParseFault::FailedSuites(1)),
                "f-fail" => Ok([1, 1, 0, 0]),
                other => panic!("unknown case {other}"),
            };
            assert_eq!(jest_counts_of(&report), expected, "{release} {case}");
            *releases.entry(release).or_default() += 1;
        }
        assert_eq!(
            releases.into_iter().collect::<Vec<_>>(),
            ["28.0.0", "28.1.3", "29.7.0", "30.0.0", "30.5.2"].map(|v| (v.to_string(), 6))
        );
    }

    #[test]
    fn runner_evidence_jest_report_table() {
        for (label, report, expected) in [
            (
                "pass",
                jest_report([1, 0, 0, 0], [1, 0, 1], &[("passed", &["passed"])]),
                Ok([1, 0, 0, 0]),
            ),
            (
                "mixed, 28",
                jest_report(
                    [2, 0, 1, 1],
                    [1, 0, 1],
                    &[("passed", &["passed", "pending", "todo", "passed"])],
                ),
                Ok([2, 0, 1, 1]),
            ),
            (
                "mixed, 29 and 30",
                jest_report(
                    [2, 0, 1, 1],
                    [1, 0, 1],
                    &[("focused", &["passed", "pending", "todo", "passed"])],
                ),
                Ok([2, 0, 1, 1]),
            ),
            (
                "nothing ran",
                jest_report(
                    [0, 0, 1, 1],
                    [1, 0, 1],
                    &[("focused", &["pending", "todo"])],
                ),
                Ok([0, 0, 1, 1]),
            ),
            (
                "totals rewritten by a project's testResultsProcessor",
                jest_report(
                    [1, 0, 0, 0],
                    [1, 0, 2],
                    &[("failed", &["failed"]), ("passed", &["passed"])],
                )
                .replace("\"numTotalTests\":1", "\"numTotalTests\":2"),
                Err(ParseFault::FailedSuites(1)),
            ),
        ] {
            assert_eq!(jest_counts_of(&report), expected, "{label}");
        }
        let none = jest_counts(
            jest_report(
                [0, 0, 1, 1],
                [1, 0, 1],
                &[("focused", &["pending", "todo"])],
            )
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(
            judge("Jest", none).unwrap_err(),
            "Jest ran no tests for this step (report: 0 passed, 0 failed, 1 skipped, 1 todo)"
        );
    }

    #[test]
    fn runner_evidence_jest_contradiction_table() {
        let good = jest_report(
            [1, 0, 1, 0],
            [2, 0, 2],
            &[("passed", &["passed"]), ("passed", &["disabled"])],
        );
        assert_eq!(jest_counts_of(&good), Ok([1, 0, 1, 0]));
        for key in [
            "numPassedTestSuites",
            "numFailedTestSuites",
            "numPendingTestSuites",
            "numTotalTestSuites",
            "numRuntimeErrorTestSuites",
            "numPassedTests",
            "numFailedTests",
            "numPendingTests",
            "numTodoTests",
            "numTotalTests",
            "success",
            "wasInterrupted",
            "testResults",
        ] {
            let name = format!("\"{key}\":");
            for (label, report) in [
                ("missing", good.replace(&name, "\"other\":")),
                (
                    "wrong type",
                    good.replace(&name, &format!("{name}\"x\",\"other\":")),
                ),
                ("doubled", good.replacen('{', &format!("{{{name}1,"), 1)),
            ] {
                assert_eq!(
                    jest_counts_of(&report),
                    Err(ParseFault::Unreadable),
                    "{key} {label}"
                );
            }
        }
        for (from, to, fault) in [
            (
                "\"numFailedTestSuites\":0",
                "\"numFailedTestSuites\":1",
                ParseFault::FailedSuites(1),
            ),
            (
                "\"numRuntimeErrorTestSuites\":0",
                "\"numRuntimeErrorTestSuites\":2",
                ParseFault::FailedSuites(2),
            ),
            (
                "\"success\":true",
                "\"success\":false",
                ParseFault::NotSuccessful,
            ),
            (
                "\"wasInterrupted\":false",
                "\"wasInterrupted\":true",
                ParseFault::NotSuccessful,
            ),
            (
                "\"numTotalTests\":2",
                "\"numTotalTests\":3",
                ParseFault::Inconsistent,
            ),
            (
                "\"numTotalTestSuites\":2",
                "\"numTotalTestSuites\":3",
                ParseFault::Inconsistent,
            ),
            (
                "\"numPassedTestSuites\":2",
                "\"numPassedTestSuites\":1",
                ParseFault::Inconsistent,
            ),
            (
                "\"status\":\"disabled\"",
                "\"status\":\"passed\"",
                ParseFault::Inconsistent,
            ),
            (
                "\"status\":\"disabled\"",
                "\"status\":\"other\"",
                ParseFault::Unreadable,
            ),
        ] {
            let report = good.replacen(from, to, 1);
            assert_ne!(report, good, "{from}");
            assert_eq!(jest_counts_of(&report), Err(fault), "{from} -> {to}");
        }
        // The sum of the suites still agrees, but no suite passed.
        let none_passed = good
            .replacen("\"numPassedTestSuites\":2", "\"numPassedTestSuites\":0", 1)
            .replacen(
                "\"numPendingTestSuites\":0",
                "\"numPendingTestSuites\":2",
                1,
            );
        assert_eq!(jest_counts_of(&none_passed), Err(ParseFault::Inconsistent));
        for text in ["", "[]", "{}", "not json"] {
            assert_eq!(jest_counts_of(text), Err(ParseFault::Unreadable), "{text}");
        }
        let failed = jest_report(
            [1, 1, 0, 0],
            [0, 1, 1],
            &[("failed", &["passed", "failed"])],
        );
        assert_eq!(jest_counts_of(&failed), Ok([1, 1, 0, 0]));
        let counts = jest_counts(failed.as_bytes()).unwrap();
        assert_eq!(
            judge("Jest", counts).unwrap_err(),
            "Jest's test report lists 1 failed test(s) although Jest exited 0"
        );
    }

    #[test]
    fn runner_evidence_jest_recheck_table() {
        let RunnerRecognition::Runner(step) = recognise(&mocha_words(JEST_WORDS)) else {
            panic!("the planned command must be recognised");
        };
        let project = || {
            let tmp = tempfile::tempdir().unwrap();
            let root = dunce::canonicalize(tmp.path()).unwrap();
            std::fs::create_dir_all(root.join("node_modules/jest/bin")).unwrap();
            for (name, body) in [
                ("package.json", "{\"scripts\":{\"test\":\"jest\"}}\n"),
                (
                    "node_modules/jest/package.json",
                    "{\"name\":\"jest\",\"version\":\"30.5.2\"}\n",
                ),
                ("node_modules/jest/bin/jest.js", "// x\n"),
            ] {
                std::fs::write(root.join(name), body).unwrap();
            }
            (tmp, root)
        };
        for (scripts, reason) in [
            (
                "{\"test\":\"jest --bail\"}",
                "the `test` script of package.json is not exactly `jest`",
            ),
            (
                "{\"pretest\":\"node x.js\",\"test\":\"jest\"}",
                "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `jest` run would skip",
            ),
        ] {
            let (_tmp, root) = project();
            std::fs::write(
                root.join("package.json"),
                format!("{{\"scripts\":{scripts}}}\n"),
            )
            .unwrap();
            assert_eq!(
                recheck_before_spawn(&step, &root, &root),
                Err(format!(
                    "refusing to start Jest: the project changed after planning, {reason}"
                )),
                "{scripts}"
            );
        }
        let (_tmp, root) = project();
        assert_eq!(recheck_before_spawn(&step, &root, &root), Ok(()));
        std::fs::write(
            root.join("node_modules/jest/package.json"),
            "{\"name\":\"jest\",\"version\":\"30.5.3\"}\n",
        )
        .unwrap();
        assert_eq!(
            recheck_before_spawn(&step, &root, &root),
            Err("refusing to start Jest: the project changed after planning, the installed Jest is version 30.5.3; fast scope plans Jest 28.0.0 to 30.5.2 only (five releases were tried, and other releases have not been checked)".to_string())
        );
        let (_tmp, root) = project();
        std::fs::remove_file(root.join("node_modules/jest/bin/jest.js")).unwrap();
        assert_eq!(
            recheck_before_spawn(&step, &root, &root),
            Err(format!(
                "refusing to start Jest: the project changed after planning, {}",
                jest_not_installed_text()
            ))
        );
    }

    /// Another accepted release, or another copy of the same one, must not take
    /// the place of the installation the run started with.
    #[test]
    fn runner_evidence_a_run_keeps_the_mocha_or_jest_it_started_with() {
        let mocha = format!("{MOCHA_PLANNED} test/a.test.js");
        for (package, words, first, second) in [
            ("jest", JEST_WORDS, "30.5.2", "29.7.0"),
            ("mocha", mocha.as_str(), "12.0.3", "11.8.0"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = dunce::canonicalize(tmp.path()).unwrap();
            let folder = root.join("node_modules").join(package);
            std::fs::create_dir_all(folder.join("bin")).unwrap();
            let manifest = |version: &str| {
                std::fs::write(
                    folder.join("package.json"),
                    format!("{{\"name\":\"{package}\",\"version\":\"{version}\"}}\n"),
                )
                .unwrap();
            };
            manifest(first);
            std::fs::write(folder.join(format!("bin/{package}.js")), "// x\n").unwrap();
            std::fs::write(
                root.join("package.json"),
                format!("{{\"scripts\":{{\"test\":\"{package}\"}}}}\n"),
            )
            .unwrap();
            let RunnerRecognition::Runner(step) = recognise(&mocha_words(words)) else {
                panic!("the planned command must be recognised: {package}");
            };
            let mut steps = [None, Some(step)];
            pin_installs(&mut steps, &root);
            let step = steps[1].as_ref().unwrap();
            assert_eq!(step.installed.as_ref().unwrap().version, first);
            assert_eq!(same_install(step, &root), Ok(()));
            manifest(second);
            assert_eq!(
                same_install(step, &root),
                Err(format!(
                    "the installed {} is not the copy this run started with (version {first} then, {second} now)",
                    step.kind.display
                ))
            );
            if package == "jest" {
                assert!(
                    recheck_before_spawn(step, &root, &root)
                        .unwrap_err()
                        .contains("is not the copy this run started with")
                );
            }
            manifest(first);
            assert_eq!(same_install(step, &root), Ok(()));
            // Not there when the run starts, and back before the step starts.
            let away = root.join("away");
            std::fs::rename(&folder, &away).unwrap();
            let RunnerRecognition::Runner(again) = recognise(&mocha_words(words)) else {
                panic!("the planned command must be recognised: {package}");
            };
            let mut late = [Some(again)];
            pin_installs(&mut late, &root);
            std::fs::rename(&away, &folder).unwrap();
            assert_eq!(
                same_install(late[0].as_ref().unwrap(), &root),
                Err(format!(
                    "the installed {} is not the copy this run started with (version none then, {first} now)",
                    step.kind.display
                ))
            );
            #[cfg(unix)]
            {
                let copy = root.join("store");
                std::fs::rename(&folder, &copy).unwrap();
                std::os::unix::fs::symlink(&copy, &folder).unwrap();
                assert!(same_install(step, &root).is_err(), "{package}");
            }
        }
    }
}
