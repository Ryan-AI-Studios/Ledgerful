//! Go planners (0694 fast scope, 0695 full scope).
//!
//! `FastEcosystem::for_repository` selects Go after Cargo, Deno and Python, and
//! `classify_fast_plan_prefix` calls `plan_fast_steps`. The planner works from
//! the changed paths and the files on disk only: it never reads Go source or
//! `go.mod`, never runs `go list`, and never uses the test index. It plans only
//! `go test <package directories>`, adds no flag, and never plans a fast step
//! with an empty package list. The full plan gets one whole-project
//! `go test ./...` step from `go_full_step`, only when the project holds a
//! `.go` file that `./...` could list by name. CI proves the planned commands
//! and refusals, never `go`'s execution.

use super::VerificationStep;
use super::deno::{
    MAX_ARG_BYTES, has_only_normal_components, is_regular_file_within, list_text,
    normalize_utf8_path,
};
use super::ecosystem::NO_PLANNER_TRIGGER;
use super::embedded::{MAX_WALK_ENTRIES, pinned_walk};
use super::non_code::{
    is_git_ignore_file, is_non_code_cheap_path, is_packaging_or_bump_script, normalize_cheap_path,
};
use super::python::{FOREIGN_MARKERS, MANIFEST_NAMES, MARKERS, is_root_project_document};
use crate::impact::packet::ImpactPacket;
use crate::platform::repository::RepositoryProfile;
use crate::verify::timeouts::DEFAULT_AUTO_TIMEOUT_SECS;
use std::collections::BTreeSet;
use std::path::Path;

const GO_TEST_PREFIX: &str = "go test";
const TEST_TIMEOUT_SECS: u64 = DEFAULT_AUTO_TIMEOUT_SECS;
const GO_OWNED_MARKERS: &[&str] = &["go.mod", "go.work"];
const MODULE_FILES: &[&str] = &["go.mod", "go.sum", "go.work", "go.work.sum"];
const GO_DOC_EXTS: &[&str] = &[
    "md", "mdx", "rst", "adoc", "png", "jpg", "jpeg", "gif", "svg", "webp",
];
const REMEDY: &str = concat!(
    "run `ledgerful verify --scope full` (plans `go test ./...` only if it finds a qualifying .go file in the root module) or ",
    own_checks_remedy!()
);

/// True when the entry exists and is not a directory, or cannot be inspected
/// for any reason other than being absent (the fail-closed rule of 0692).
fn is_blocking_entry(repo_root: &Path, name: &str) -> bool {
    match std::fs::symlink_metadata(repo_root.join(name)) {
        Ok(meta) => !meta.file_type().is_dir(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Any Python marker, any foreign marker that is not Go's own, or any manifest
/// name of another ecosystem at the root keeps the repository unselected.
fn has_blocking_entry(repo_root: &Path) -> bool {
    let foreign = FOREIGN_MARKERS
        .iter()
        .filter(|name| !GO_OWNED_MARKERS.contains(*name));
    MARKERS
        .iter()
        .chain(foreign)
        .chain(MANIFEST_NAMES.iter())
        .any(|&name| is_blocking_entry(repo_root, name))
}

pub(super) fn is_go_only_project(profile: &RepositoryProfile, repo_root: &Path) -> bool {
    profile.rust.is_none()
        && profile.node.is_none()
        && profile.deno.is_none()
        && profile.evidence.is_empty()
        && is_regular_file_within(repo_root, "go.mod")
        && !has_blocking_entry(repo_root)
}

enum GoPath {
    Source(String),
    Module(String),
    CheapDocs,
    Unowned(String),
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn extension_of(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then_some(ext)
}

fn is_go_source_name(name: &str) -> bool {
    name.strip_suffix(".go")
        .is_some_and(|stem| !stem.is_empty())
}

fn starts_ignored(segment: &str) -> bool {
    segment.starts_with('.') || segment.starts_with('_')
}

fn classify_path(path: &Path) -> GoPath {
    let Some(norm) = normalize_utf8_path(path) else {
        return GoPath::Unowned(normalize_cheap_path(path));
    };
    if !has_only_normal_components(&norm) || norm.chars().any(char::is_control) {
        return GoPath::Unowned(norm);
    }
    if is_packaging_or_bump_script(Path::new(&norm)) {
        return GoPath::Unowned(norm);
    }
    if is_git_ignore_file(Path::new(&norm)) {
        return GoPath::CheapDocs;
    }
    if is_root_project_document(&norm) {
        return GoPath::CheapDocs;
    }
    let is_module = MODULE_FILES.contains(&file_name(&norm))
        || norm.split('/').any(|segment| segment == "vendor");
    if is_module {
        return GoPath::Module(norm);
    }
    if is_go_source_name(file_name(&norm)) {
        let ignored = starts_ignored(file_name(&norm))
            || directory_of(&norm)
                .split('/')
                .any(|segment| starts_ignored(segment) || segment == "testdata");
        return if ignored {
            GoPath::Unowned(norm)
        } else {
            GoPath::Source(norm)
        };
    }
    let cheap = is_non_code_cheap_path(Path::new(&norm));
    let is_root_cheap = !norm.contains('/') && norm != "docs";
    let is_doc_ext = extension_of(file_name(&norm)).is_some_and(|ext| GO_DOC_EXTS.contains(&ext));
    if cheap && (is_root_cheap || is_doc_ext) {
        return GoPath::CheapDocs;
    }
    GoPath::Unowned(norm)
}

pub(super) fn only_cheap_docs(packet: &ImpactPacket) -> bool {
    !packet.changes.is_empty()
        && packet.changes.iter().all(|change| {
            let old_cheap = match &change.old_path {
                Some(old) => matches!(classify_path(old), GoPath::CheapDocs),
                None => true,
            };
            matches!(classify_path(&change.path), GoPath::CheapDocs) && old_cheap
        })
}

/// 0698: true when this planner takes `path` as a document or image. It only
/// words the result of a run; it plans nothing.
pub(super) fn is_cheap_document(path: &Path) -> bool {
    matches!(classify_path(path), GoPath::CheapDocs)
}

struct Collected {
    unowned: BTreeSet<String>,
    modules: BTreeSet<String>,
    sources: BTreeSet<String>,
}

fn collect(packet: &ImpactPacket) -> Collected {
    let mut collected = Collected {
        unowned: BTreeSet::new(),
        modules: BTreeSet::new(),
        sources: BTreeSet::new(),
    };
    for change in &packet.changes {
        for path in std::iter::once(&change.path).chain(change.old_path.iter()) {
            match classify_path(path) {
                GoPath::Source(norm) => {
                    collected.sources.insert(norm);
                }
                GoPath::Module(norm) => {
                    collected.modules.insert(norm);
                }
                GoPath::Unowned(norm) => {
                    collected.unowned.insert(norm);
                }
                GoPath::CheapDocs => {}
            }
        }
    }
    collected
}

fn escape_control_chars(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_control() {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

fn listed(names: &BTreeSet<String>) -> String {
    let items: Vec<String> = names.iter().cloned().collect();
    list_text(&items)
}

/// One segment of a package directory: starts with an ASCII letter or digit,
/// holds only ASCII letters, digits, `.`, `_` and `-`, and no two dots in a
/// row (`...` is a wildcard for the go command).
fn is_safe_segment(segment: &str) -> bool {
    segment
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        && !segment.contains("..")
}

fn has_safe_directory(path: &str) -> bool {
    let dir = directory_of(path);
    dir.is_empty() || dir.split('/').all(is_safe_segment)
}

/// True when the directory or an ancestor below the root holds a regular file
/// `go.mod`. The root itself is the module being planned and is skipped.
fn in_nested_module(repo_root: &Path, dir: &str) -> bool {
    let mut prefix = String::new();
    for segment in dir.split('/').filter(|segment| !segment.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(segment);
        if is_regular_file_within(repo_root, &format!("{prefix}/go.mod")) {
            return true;
        }
    }
    false
}

/// Returns the checked path when every segment of `rel` below the root is a
/// real directory (a symbolic link anywhere in the path is not), or `None`
/// otherwise.
fn real_directory(repo_root: &Path, rel: &str) -> Option<std::path::PathBuf> {
    let mut current = repo_root.to_path_buf();
    for segment in rel.split('/').filter(|segment| !segment.is_empty()) {
        current.push(segment);
        if !current
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_dir())
        {
            return None;
        }
    }
    Some(current)
}

fn is_test_file_name(name: &str) -> bool {
    name.ends_with("_test.go") && !starts_ignored(name)
}

enum PackageState {
    Unreadable,
    NoTests,
    HasTests,
}

/// Lists the package directory completely. Any failure, including an `Err`
/// item while iterating, is `Unreadable`; an entry is never skipped. Only a
/// regular file (not a symbolic link) named `*_test.go` counts.
fn inspect_package(repo_root: &Path, dir: &str) -> PackageState {
    let Some(path) = real_directory(repo_root, dir) else {
        return PackageState::Unreadable;
    };
    let Ok(entries) = std::fs::read_dir(&path) else {
        return PackageState::Unreadable;
    };
    let mut found = false;
    for entry in entries {
        let Ok(entry) = entry else {
            return PackageState::Unreadable;
        };
        let Ok(kind) = entry.file_type() else {
            return PackageState::Unreadable;
        };
        if !kind.is_file() {
            continue;
        }
        if entry.file_name().to_str().is_some_and(is_test_file_name) {
            found = true;
        }
    }
    if found {
        PackageState::HasTests
    } else {
        PackageState::NoTests
    }
}

/// The command-line spelling of a package directory: `.` or `./<dir>`.
fn package_arg(dir: &str) -> String {
    if dir.is_empty() {
        ".".to_string()
    } else {
        format!("./{dir}")
    }
}

pub(super) fn plan_fast_steps(
    packet: &ImpactPacket,
    repo_root: &Path,
) -> Result<Vec<VerificationStep>, String> {
    if !is_regular_file_within(repo_root, "go.mod") {
        return Err(NO_PLANNER_TRIGGER.to_string());
    }
    let mut control: BTreeSet<String> = BTreeSet::new();
    for change in &packet.changes {
        for path in std::iter::once(&change.path).chain(change.old_path.iter()) {
            let norm = normalize_cheap_path(path.as_path());
            if norm.chars().any(char::is_control) {
                control.insert(norm);
            }
        }
    }
    if !control.is_empty() {
        let escaped: Vec<String> = control
            .iter()
            .map(String::as_str)
            .map(escape_control_chars)
            .collect();
        let list = list_text(&escaped);
        return Err(format!(
            "changed path(s) contain control characters: {list}; {REMEDY}"
        ));
    }
    let collected = collect(packet);
    if !collected.unowned.is_empty() {
        let list = listed(&collected.unowned);
        return Err(format!(
            "changed path(s) outside what fast scope covers on a Go project: {list}; {REMEDY}"
        ));
    }
    if !collected.modules.is_empty() {
        let list = listed(&collected.modules);
        return Err(format!(
            "changed Go module or vendor file(s) that can affect many packages, which fast scope cannot select: {list}; {REMEDY}"
        ));
    }
    let special: BTreeSet<String> = collected
        .sources
        .iter()
        .filter(|path| !has_safe_directory(path.as_str()))
        .cloned()
        .collect();
    if !special.is_empty() {
        let list = listed(&special);
        return Err(format!(
            "changed Go package path(s) contain characters that the go command or the command line may treat specially: {list}; {REMEDY}"
        ));
    }
    let nested: BTreeSet<String> = collected
        .sources
        .iter()
        .filter(|path| in_nested_module(repo_root, directory_of(path.as_str())))
        .cloned()
        .collect();
    if !nested.is_empty() {
        let list = listed(&nested);
        return Err(format!(
            "changed Go file(s) in a nested module, which fast scope does not plan (it plans only the root module): {list}; {REMEDY}"
        ));
    }
    let dirs: BTreeSet<String> = collected
        .sources
        .iter()
        .map(|path| directory_of(path.as_str()).to_string())
        .collect();
    let mut unreadable: BTreeSet<String> = BTreeSet::new();
    let mut without_tests: BTreeSet<String> = BTreeSet::new();
    for dir in &dirs {
        match inspect_package(repo_root, dir) {
            PackageState::Unreadable => {
                unreadable.insert(package_arg(dir));
            }
            PackageState::NoTests => {
                without_tests.insert(package_arg(dir));
            }
            PackageState::HasTests => {}
        }
    }
    if !unreadable.is_empty() {
        let list = listed(&unreadable);
        return Err(format!(
            "changed Go package directory(ies) not found or not readable on disk: {list}; {REMEDY}"
        ));
    }
    if !without_tests.is_empty() {
        let list = listed(&without_tests);
        return Err(format!(
            "no Go test file found in package directory(ies) (a package needs a file named *_test.go): {list}; {REMEDY}"
        ));
    }
    let args: Vec<String> = dirs.iter().map(|dir| package_arg(dir.as_str())).collect();
    let joined = args.join(" ");
    let count = args.len();
    let bytes = joined.len();
    if bytes > MAX_ARG_BYTES {
        return Err(format!(
            "too many changed packages to pass on one command line ({count} packages, {bytes} bytes of arguments, limit {MAX_ARG_BYTES}); {REMEDY}"
        ));
    }
    if args.is_empty() {
        return Err(format!(
            "no Go package selected from the changed paths; {REMEDY}"
        ));
    }
    let mut step = VerificationStep {
        command: format!("{GO_TEST_PREFIX} {joined}"),
        timeout_secs: TEST_TIMEOUT_SECS,
        description: format!("Scoped: go test on {count} package(s)"),
        shell: false,
        budget_source: None,
    };
    crate::verify::runner::stamp_auto_budget(&mut step, None);
    Ok(vec![step])
}

const FULL_COMMAND: &str = "go test ./...";
const FULL_DESCRIPTION: &str = "Test (go)";

/// True when the project holds a `.go` file that `go test ./...` could list: a
/// regular file whose name ends `.go` (exact lowercase suffix, a non-empty stem,
/// not starting with `.` or `_`), none of whose root-relative folders starts
/// with `.` or `_` or is named `testdata` or `vendor`, and that is not inside a
/// nested module. Fails toward planning: a reached cap, a walk error, a path
/// outside the root and a non-UTF-8 folder name (unless that folder is skipped
/// by its leading `.` or `_`) all return true.
pub(super) fn has_go_files(root: &Path) -> bool {
    has_go_files_within(root, MAX_WALK_ENTRIES)
}

pub(super) fn has_go_files_within(root: &Path, max_entries: usize) -> bool {
    for (seen, entry) in pinned_walk(root).build().enumerate() {
        if seen >= max_entries {
            return true;
        }
        let Ok(entry) = entry else {
            return true;
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !is_go_source_name(&name) || starts_ignored(&name) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            return true;
        };
        let parent = relative.parent().unwrap_or_else(|| Path::new(""));
        let folders: Vec<String> = parent
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        let in_skipped_folder = folders.iter().any(|folder| {
            starts_ignored(folder) || matches!(folder.as_str(), "testdata" | "vendor")
        });
        if in_skipped_folder {
            continue;
        }
        if parent.to_str().is_some() && in_nested_module(root, &folders.join("/")) {
            continue;
        }
        return true;
    }
    false
}

/// The one full-plan step on a Go-only project that holds a counted `.go` file.
pub(crate) fn go_full_step(
    profile: &RepositoryProfile,
    repo_root: &Path,
) -> Option<crate::config::model::VerifyStep> {
    if !is_go_only_project(profile, repo_root) || !has_go_files(repo_root) {
        return None;
    }
    Some(crate::config::model::VerifyStep {
        description: FULL_DESCRIPTION.to_string(),
        command: FULL_COMMAND.to_string(),
        timeout_secs: None,
        shell: false,
    })
}
