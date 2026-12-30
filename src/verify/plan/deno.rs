//! Fast-scope planner for a Deno project (0691).
//!
//! `classify_fast_plan_prefix` calls `plan_fast_steps` when
//! `FastEcosystem::for_mapped_source` selects `Deno`. The planner works from
//! the changed paths and the files on disk, never from the index:
//! `test_mapping` has no rows for `Deno.test("x", () => {})`. It returns the
//! command steps, or a refusal trigger for `mapping_cannot_scope_outcome`. It
//! never plans a Deno task and never plans a command with an empty file list.
//! All Deno CLI behaviour (flags, glob expansion, include and exclude
//! settings) is unverified: CI proves the plan, never Deno's execution.

use super::VerificationStep;
use super::ecosystem::NO_PLANNER_TRIGGER;
use super::non_code::{
    is_git_ignore_file, is_non_code_cheap_path, is_packaging_or_bump_script, normalize_cheap_path,
};
use crate::impact::packet::ImpactPacket;
use crate::platform::repository::{DenoProfile, RepositoryProfile};
use crate::verify::timeouts::DEFAULT_AUTO_TIMEOUT_SECS;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

const SCRIPT_EXTS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs"];
const TEST_EXTS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs"];
const DOC_EXTS: &[&str] = &[
    "md", "mdx", "txt", "rst", "adoc", "png", "jpg", "jpeg", "gif", "svg", "webp",
];
const BLOCKING_TASKS: &[&str] = &["fmt", "lint", "test:ci"];
const GLOB_CHARS: &[char] = &['*', '?', '[', ']', '{', '}'];
pub(super) const MAX_ARG_BYTES: usize = 6000;
const LIST_LIMIT: usize = 5;
const FMT_TIMEOUT_SECS: u64 = 60;
const REMEDY: &str = concat!(
    "run `ledgerful verify --scope full` or ",
    own_checks_remedy!()
);

/// A normalized path split at its last `/` and the last `.` of its file name.
struct PathParts<'a> {
    dir: &'a str,
    stem: &'a str,
    ext: &'a str,
}

fn split_path(path: &str) -> Option<PathParts<'_>> {
    let (dir, name) = match path.rfind('/') {
        Some(index) => path.split_at(index + 1),
        None => ("", path),
    };
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some(PathParts { dir, stem, ext })
}

fn has_ext(ext: &str, list: &[&str]) -> bool {
    list.contains(&ext)
}

fn is_script(path: &str) -> bool {
    split_path(path).is_some_and(|parts| has_ext(parts.ext, SCRIPT_EXTS))
}

/// A Deno test file by name: stem `test`, or ending `_test` or `.test`.
/// Deliberately not `is_test_path` (`test_mapping.rs`), which lacks `_test.ts`
/// and treats everything under `tests/` as a test.
fn is_test_file(path: &str) -> bool {
    split_path(path).is_some_and(|parts| {
        has_ext(parts.ext, TEST_EXTS)
            && (parts.stem == "test"
                || parts.stem.ends_with("_test")
                || parts.stem.ends_with(".test"))
    })
}

/// True when `rel` names an existing regular file whose every ancestor below
/// `repo_root` is a real directory, not a symbolic link.
pub(super) fn is_regular_file_within(repo_root: &Path, rel: &str) -> bool {
    let mut current = repo_root.to_path_buf();
    let mut rest = rel;
    loop {
        let (segment, remainder) = match rest.split_once('/') {
            Some((segment, remainder)) => (segment, Some(remainder)),
            None => (rest, None),
        };
        current.push(segment);
        let Ok(meta) = current.symlink_metadata() else {
            return false;
        };
        let ok = if remainder.is_some() {
            meta.file_type().is_dir()
        } else {
            meta.file_type().is_file()
        };
        if !ok {
            return false;
        }
        match remainder {
            Some(remainder) => rest = remainder,
            None => return true,
        }
    }
}

/// Existing `<dir>/<stem>_test.<ext>` and `<dir>/<stem>.test.<ext>` regular
/// files (not symbolic links) in the same directory, for every test extension.
fn sibling_tests(path: &str, repo_root: &Path) -> Vec<String> {
    let Some(parts) = split_path(path) else {
        return Vec::new();
    };
    let (dir, stem) = (parts.dir, parts.stem);
    let mut found = Vec::new();
    for ext in TEST_EXTS {
        for infix in ["_test", ".test"] {
            let candidate = format!("{dir}{stem}{infix}.{ext}");
            if is_regular_file_within(repo_root, &candidate) {
                found.push(candidate);
            }
        }
    }
    found
}

/// Normalized path text only when the original path is valid UTF-8.
pub(super) fn normalize_utf8_path(path: &Path) -> Option<String> {
    let mut norm = path.to_str()?.replace('\\', "/");
    while let Some(stripped) = norm.strip_prefix("./") {
        norm = stripped.to_string();
    }
    Some(norm)
}

pub(super) fn has_only_normal_components(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|segment| {
            let mut components = Path::new(segment).components();
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
        })
}

fn has_bang_segment(path: &str) -> bool {
    path.split('/').any(|segment| segment.starts_with('!'))
}

enum DenoPath {
    Script(String),
    CheapDocs,
    Unowned(String),
}

fn classify_path(path: &Path) -> DenoPath {
    let Some(norm) = normalize_utf8_path(path) else {
        return DenoPath::Unowned(normalize_cheap_path(path));
    };
    if !has_only_normal_components(&norm) {
        return DenoPath::Unowned(norm);
    }
    if is_packaging_or_bump_script(Path::new(&norm)) {
        return DenoPath::Unowned(norm);
    }
    if is_script(&norm) {
        return DenoPath::Script(norm);
    }
    if is_git_ignore_file(Path::new(&norm)) {
        return DenoPath::CheapDocs;
    }
    let is_cheap_path = is_non_code_cheap_path(Path::new(&norm));
    // `CHEAP_EXACT` is private to `non_code.rs`; its remaining entries (minus
    // the bump scripts handled above) are root-level files. `"docs"` is the
    // only other slashless cheap name and is a directory, not a file.
    let is_root_cheap = !norm.contains('/') && norm != "docs";
    let is_document = split_path(&norm).is_some_and(|parts| has_ext(parts.ext, DOC_EXTS));
    if is_cheap_path && (is_root_cheap || is_document) {
        DenoPath::CheapDocs
    } else {
        DenoPath::Unowned(norm)
    }
}

/// True when the packet has at least one change and every changed path (and
/// `old_path` when present) is a valid UTF-8 normalized path made only of
/// normal components, is a cheap docs path, is not under `packaging/`, and is
/// not a script.
pub(super) fn only_cheap_docs(packet: &ImpactPacket) -> bool {
    !packet.changes.is_empty()
        && packet.changes.iter().all(|change| {
            let old_cheap = match &change.old_path {
                Some(old) => matches!(classify_path(old), DenoPath::CheapDocs),
                None => true,
            };
            matches!(classify_path(&change.path), DenoPath::CheapDocs) && old_cheap
        })
}

/// 0698: true when this planner takes `path` as a document or image. It only
/// words the result of a run; it plans nothing.
pub(super) fn is_cheap_document(path: &Path) -> bool {
    matches!(classify_path(path), DenoPath::CheapDocs)
}

struct Script {
    path: String,
    present: bool,
    deleted: bool,
}

struct Changes {
    /// Paths (including `old_path`) that are neither a script nor cheap.
    unowned: Vec<String>,
    /// Unique script paths, sorted ascending by the normalized string.
    scripts: Vec<Script>,
    /// Unique script paths that a rename moved away from.
    old_scripts: Vec<String>,
    /// Script paths that a rename moved to a path that is not a script.
    removed_old_scripts: Vec<String>,
}

fn collect_changes(packet: &ImpactPacket, repo_root: &Path) -> Changes {
    let mut unowned: BTreeSet<String> = BTreeSet::new();
    let mut scripts: BTreeMap<String, bool> = BTreeMap::new();
    let mut old_scripts: BTreeSet<String> = BTreeSet::new();
    let mut removed_old_scripts: BTreeSet<String> = BTreeSet::new();
    for change in &packet.changes {
        let new_path = classify_path(&change.path);
        let new_is_script = matches!(new_path, DenoPath::Script(_));
        if let Some(old) = &change.old_path {
            match classify_path(old) {
                DenoPath::Script(old) => {
                    if !new_is_script {
                        removed_old_scripts.insert(old.clone());
                    }
                    old_scripts.insert(old);
                }
                DenoPath::CheapDocs => {}
                DenoPath::Unowned(old) => {
                    unowned.insert(old);
                }
            }
        }
        match new_path {
            DenoPath::Script(path) => {
                // Staged and worktree entries for one path collapse here.
                *scripts.entry(path).or_insert(false) |= change.status == "Deleted";
            }
            DenoPath::CheapDocs => {}
            DenoPath::Unowned(path) => {
                unowned.insert(path);
            }
        }
    }
    let scripts = scripts
        .into_iter()
        .map(|(path, deleted)| {
            let present = is_regular_file_within(repo_root, &path);
            Script {
                path,
                present,
                deleted,
            }
        })
        .collect();
    Changes {
        unowned: unowned.into_iter().collect(),
        scripts,
        old_scripts: old_scripts.into_iter().collect(),
        removed_old_scripts: removed_old_scripts.into_iter().collect(),
    }
}

/// At most `LIST_LIMIT` names, then `, and {k} more`.
pub(super) fn list_text(paths: &[String]) -> String {
    let shown = paths
        .iter()
        .take(LIST_LIMIT)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > LIST_LIMIT {
        let more = paths.len() - LIST_LIMIT;
        format!("{shown}, and {more} more")
    } else {
        shown
    }
}

/// R-D: a workspace, or a task that full scope would run instead of the
/// built-in command.
fn project_settings_refusal(deno: &DenoProfile) -> Option<String> {
    if deno.workspaces_declared {
        return Some(format!(
            "Deno workspace declared; fast scope plans no built-in Deno commands for a workspace; {REMEDY}"
        ));
    }
    let declared: Vec<&str> = BLOCKING_TASKS
        .iter()
        .copied()
        .filter(|task| deno.tasks.contains(*task))
        .collect();
    if declared.is_empty() {
        return None;
    }
    let names = declared.join(", ");
    Some(format!(
        "Deno config declares task(s) {names}; fast scope cannot pass file arguments to a task; {REMEDY}"
    ))
}

/// R-B: the changed test files plus the sibling tests of every changed source
/// file and of a rename's `old_path`. Every changed source file, and every
/// script a rename moved to a non-script path, needs at least one sibling
/// test, and the selected set must not be empty.
fn select_tests(changes: &Changes, repo_root: &Path) -> Result<Vec<String>, String> {
    let mut tests: BTreeSet<String> = BTreeSet::new();
    let mut uncovered: BTreeSet<String> = BTreeSet::new();
    for script in &changes.scripts {
        if is_test_file(&script.path) {
            if script.present {
                tests.insert(script.path.clone());
            }
        } else {
            let siblings = sibling_tests(&script.path, repo_root);
            if siblings.is_empty() {
                uncovered.insert(script.path.clone());
            } else {
                tests.extend(siblings);
            }
        }
    }
    for old in changes.old_scripts.iter().filter(|old| !is_test_file(old)) {
        tests.extend(sibling_tests(old, repo_root));
    }
    for old in changes
        .removed_old_scripts
        .iter()
        .filter(|old| !is_test_file(old))
    {
        let siblings = sibling_tests(old, repo_root);
        if siblings.is_empty() {
            uncovered.insert(old.clone());
        } else {
            tests.extend(siblings);
        }
    }
    if uncovered.is_empty() && !tests.is_empty() {
        return Ok(tests.into_iter().collect());
    }
    let listed: Vec<String> = if uncovered.is_empty() {
        let mut listed: BTreeSet<String> = changes
            .scripts
            .iter()
            .map(|script| script.path.clone())
            .collect();
        listed.extend(
            changes
                .old_scripts
                .iter()
                .filter(|old| !is_test_file(old))
                .cloned(),
        );
        if listed.is_empty() {
            listed.extend(changes.old_scripts.iter().cloned());
        }
        listed.into_iter().collect()
    } else {
        uncovered.into_iter().collect()
    };
    let list = list_text(&listed);
    Err(format!(
        "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: {list}; {REMEDY}"
    ))
}

/// One rendered argument: `./`-prefixed when it starts with `-` (never `--`,
/// which `deno test` would forward to the test script), then shell-quoted so
/// spaces, quotes and `$` survive `shlex::split`. `None` when the path holds a
/// control character (including NUL).
fn render_arg(path: &str) -> Option<String> {
    if path.chars().any(char::is_control) {
        return None;
    }
    let arg = if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_string()
    };
    shlex::try_quote(&arg)
        .ok()
        .map(std::borrow::Cow::into_owned)
}

fn shell_quote_refusal(unquotable: &[String]) -> String {
    let list = list_text(unquotable);
    format!("changed path(s) cannot be shell-quoted: {list}; {REMEDY}")
}

fn render_list(paths: &[String]) -> Result<String, String> {
    let mut args = Vec::with_capacity(paths.len());
    let mut unquotable = Vec::new();
    for path in paths {
        match render_arg(path) {
            Some(arg) => args.push(arg),
            None => unquotable.push(path.clone()),
        }
    }
    if unquotable.is_empty() {
        return Ok(args.join(" "));
    }
    Err(shell_quote_refusal(&unquotable))
}

fn step(command: String, timeout_secs: u64, description: String) -> VerificationStep {
    VerificationStep {
        command,
        timeout_secs,
        description,
        shell: false,
        budget_source: None,
    }
}

/// Plans `deno fmt --check`, `deno lint` and `deno test --cached-only` for the
/// changed files, or returns the refusal trigger.
pub(super) fn plan_fast_steps(
    packet: &ImpactPacket,
    profile: &RepositoryProfile,
    repo_root: &Path,
) -> Result<Vec<VerificationStep>, String> {
    // Fail closed: unreachable through the selector.
    let Some(deno) = profile.deno.as_ref() else {
        return Err(NO_PLANNER_TRIGGER.to_string());
    };
    if let Some(trigger) = project_settings_refusal(deno) {
        return Err(trigger);
    }
    let changes = collect_changes(packet, repo_root);

    // R-A: every changed path must be a script or a cheap docs path.
    if !changes.unowned.is_empty() {
        let list = list_text(&changes.unowned);
        return Err(format!(
            "changed path(s) outside what fast scope covers on a Deno project: {list}; {REMEDY}"
        ));
    }

    // R-G: Deno may expand these characters as a glob, and a leading `!`
    // marks an exclusion pattern.
    let globbed: BTreeSet<&str> = changes
        .scripts
        .iter()
        .map(|script| script.path.as_str())
        .chain(changes.old_scripts.iter().map(String::as_str))
        .filter(|path| path.contains(GLOB_CHARS) || has_bang_segment(path))
        .collect();
    if !globbed.is_empty() {
        let globbed: Vec<String> = globbed.into_iter().map(String::from).collect();
        let list = list_text(&globbed);
        return Err(format!(
            "changed path(s) contain glob characters that Deno may expand: {list}; {REMEDY}"
        ));
    }

    // Control characters cannot be shell-quoted; refuse them before R-M so an
    // absent file does not mask the quoting refusal.
    let control: BTreeSet<&str> = changes
        .scripts
        .iter()
        .map(|script| script.path.as_str())
        .chain(changes.old_scripts.iter().map(String::as_str))
        .filter(|path| path.chars().any(char::is_control))
        .collect();
    if !control.is_empty() {
        let control: Vec<String> = control.into_iter().map(String::from).collect();
        return Err(shell_quote_refusal(&control));
    }

    // R-M: a script that is neither on disk nor deleted.
    let missing: Vec<String> = changes
        .scripts
        .iter()
        .filter(|script| !script.present && !script.deleted)
        .map(|script| script.path.clone())
        .collect();
    if !missing.is_empty() {
        let list = list_text(&missing);
        return Err(format!(
            "changed script file(s) not found on disk: {list}; {REMEDY}"
        ));
    }

    // R-B: tests determined and every changed source covered.
    let tests = select_tests(&changes, repo_root)?;
    let files: Vec<String> = changes
        .scripts
        .iter()
        .filter(|script| script.present)
        .map(|script| script.path.clone())
        .collect();

    // R-C: one command line must stay under the argument cap.
    let file_args = render_list(&files)?;
    let test_args = render_list(&tests)?;
    let (count, bytes) = if test_args.len() > file_args.len() {
        (tests.len(), test_args.len())
    } else {
        (files.len(), file_args.len())
    };
    if bytes > MAX_ARG_BYTES {
        return Err(format!(
            "too many changed files to pass on one command line ({count} files, {bytes} bytes of arguments, limit {MAX_ARG_BYTES}); {REMEDY}"
        ));
    }

    let mut steps = Vec::new();
    if !files.is_empty() {
        let file_count = files.len();
        steps.push(step(
            format!("deno fmt --check {file_args}"),
            FMT_TIMEOUT_SECS,
            format!("Scoped: deno format check ({file_count} file(s))"),
        ));
        steps.push(step(
            format!("deno lint {file_args}"),
            DEFAULT_AUTO_TIMEOUT_SECS,
            format!("Scoped: deno lint ({file_count} file(s))"),
        ));
    }
    let test_count = tests.len();
    steps.push(step(
        format!("deno test --cached-only {test_args}"),
        DEFAULT_AUTO_TIMEOUT_SECS,
        format!("Scoped: deno tests by sibling name convention ({test_count} test file(s))"),
    ));
    for planned in &mut steps {
        crate::verify::runner::stamp_auto_budget(planned, None);
    }
    Ok(steps)
}
