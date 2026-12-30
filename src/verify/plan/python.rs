//! Python planners (0692 fast scope, 0693 full scope).
//!
//! `FastEcosystem::for_repository` selects Python after Cargo and Deno, and
//! `classify_fast_plan_prefix` calls `plan_fast_steps`. The planner works from
//! the changed paths and the files on disk only: it never reads Python and
//! never uses the test index. It plans only `python -m pytest` on test files
//! found by name convention, never reads project configuration, and never
//! plans a fast step with an empty file list. The full plan gets one
//! whole-project `python -m pytest` step from `python_full_step`, only when the
//! project holds a test-named file. CI proves the planned commands, never
//! pytest's execution.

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
use crate::impact::packet::ImpactPacket;
use crate::platform::repository::RepositoryProfile;
use crate::verify::timeouts::DEFAULT_AUTO_TIMEOUT_SECS;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) const MARKERS: &[&str] = &[
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "pytest.ini",
    "tox.ini",
];
pub(super) const FOREIGN_MARKERS: &[&str] = &[
    "go.mod",
    "go.work",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "build.sbt",
    "CMakeLists.txt",
    "Gemfile",
    "composer.json",
    "Package.swift",
    "mix.exs",
    "pubspec.yaml",
    "build.zig",
    "meson.build",
    "MODULE.bazel",
    "WORKSPACE",
    "WORKSPACE.bazel",
    "global.json",
    "Directory.Build.props",
];
pub(super) const MANIFEST_NAMES: &[&str] =
    &["Cargo.toml", "package.json", "deno.json", "deno.jsonc"];
const PYTEST_PREFIX: &str = "python -m pytest";
const TEST_TIMEOUT_SECS: u64 = DEFAULT_AUTO_TIMEOUT_SECS;
const SHARED_NAMES: &[&str] = &["conftest.py", "__init__.py", "setup.py"];
const TEST_DIRS: &[&str] = &["tests", "test"];
const PY_DOC_EXTS: &[&str] = &[
    "md", "mdx", "rst", "adoc", "png", "jpg", "jpeg", "gif", "svg", "webp",
];
const ROOT_DOC_STEMS: &[&str] = &[
    "readme",
    "changelog",
    "changes",
    "history",
    "news",
    "authors",
    "contributors",
    "contributing",
    "code_of_conduct",
    "security",
    "license",
    "copying",
    "notice",
];
const ROOT_DOC_EXTS: &[&str] = &["md", "mdx", "txt", "rst", "adoc"];
const SPECIAL_CHARS: &[char] = &['[', ']', '*', '?', '{', '}', '%', '^'];
const CONVENTION: &str = "test_<name>.py or <name>_test.py beside the file, in a tests/ or test/ folder inside its folder, or at the same folder path under a root tests/ or test/ (a leading src/ is dropped; leading folders of that path may be left out when no other module of the project has the name)";
const REMEDY: &str = concat!(
    "run `ledgerful verify --scope full` (runs pytest only when test_*.py or *_test.py files exist) or ",
    own_checks_remedy!()
);

fn has_marker(repo_root: &Path) -> bool {
    MARKERS
        .iter()
        .any(|&name| is_regular_file_within(repo_root, name))
}

fn has_foreign_marker(repo_root: &Path) -> bool {
    FOREIGN_MARKERS.iter().chain(MANIFEST_NAMES.iter()).any(
        |&name| match std::fs::symlink_metadata(repo_root.join(name)) {
            Ok(meta) => !meta.file_type().is_dir(),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        },
    )
}

pub(super) fn is_python_only_project(profile: &RepositoryProfile, repo_root: &Path) -> bool {
    profile.rust.is_none()
        && profile.node.is_none()
        && profile.deno.is_none()
        && profile.evidence.is_empty()
        && has_marker(repo_root)
        && !has_foreign_marker(repo_root)
}

/// True when the project holds a file a bare `python -m pytest` would take as a
/// test file by name. Fails toward planning: a reached cap, a walk error or a
/// path outside the root all return true.
pub(super) fn has_python_tests(root: &Path) -> bool {
    has_python_tests_within(root, MAX_WALK_ENTRIES)
}

pub(super) fn has_python_tests_within(root: &Path, max_entries: usize) -> bool {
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
        let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(stem) = lower.strip_suffix(".py") else {
            continue;
        };
        if !is_test_stem(stem) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            return true;
        };
        if is_skipped_file(root, relative) {
            continue;
        }
        return true;
    }
    false
}

/// True when `relative` is in a hidden, `build` or `dist` folder or in a
/// virtual environment.
fn is_skipped_file(root: &Path, relative: &Path) -> bool {
    let in_skipped_dir = relative.parent().is_some_and(|parent| {
        parent.components().any(|component| match component {
            std::path::Component::Normal(part) => {
                let part = part.to_string_lossy();
                part.starts_with('.') || matches!(&*part, "build" | "dist")
            }
            _ => false,
        })
    });
    in_skipped_dir || in_virtual_environment(root, &root.join(relative))
}

/// `.py` paths by [`module_file`].
pub(super) type ModuleFiles = BTreeMap<String, BTreeSet<String>>;

/// None when the walk reaches the cap or cannot read an entry: no module name
/// then counts as unique.
pub(super) fn module_files_within(root: &Path, max_entries: usize) -> Option<ModuleFiles> {
    let mut files = ModuleFiles::new();
    for (seen, entry) in pinned_walk(root).build().enumerate() {
        if seen >= max_entries {
            return None;
        }
        let entry = entry.ok()?;
        if entry.file_type().is_some_and(|kind| kind.is_dir()) {
            continue;
        }
        let relative = entry.path().strip_prefix(root).ok()?;
        let path = relative.to_string_lossy().replace('\\', "/");
        let name = module_file(&path);
        if name.ends_with(".py") {
            files.entry(name).or_default().insert(path);
        }
    }
    Some(files)
}

/// A directory below `root` holding a regular file `pyvenv.cfg` is a virtual
/// environment (pytest skipped one on the host probe). Anything but a regular
/// file counts as "not a virtual environment" (the direction that plans).
fn in_virtual_environment(root: &Path, file: &Path) -> bool {
    let mut dir = file.parent();
    while let Some(current) = dir {
        if current == root {
            return false;
        }
        if std::fs::symlink_metadata(current.join("pyvenv.cfg"))
            .is_ok_and(|meta| meta.file_type().is_file())
        {
            return true;
        }
        dir = current.parent();
    }
    false
}

const FULL_DESCRIPTION: &str = "Test (pytest)";

/// The one full-plan step on a Python-only project that has test files.
pub(crate) fn python_full_step(
    profile: &RepositoryProfile,
    repo_root: &Path,
) -> Option<crate::config::model::VerifyStep> {
    if !is_python_only_project(profile, repo_root) || !has_python_tests(repo_root) {
        return None;
    }
    Some(crate::config::model::VerifyStep {
        description: FULL_DESCRIPTION.to_string(),
        command: PYTEST_PREFIX.to_string(),
        timeout_secs: None,
        shell: false,
    })
}

enum PyPath {
    Script(String),
    Shared(String),
    CheapDocs,
    Unowned(String),
}

fn split_py_path(path: &str) -> Option<(&str, &str, &str)> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some((dir, stem, ext))
}

/// The lowercase file name of the module: `cart.py` for `cart.py` and for the
/// package `cart/__init__.py`.
fn module_file(path: &str) -> String {
    let lower = path.to_lowercase();
    let package = lower
        .strip_suffix("/__init__.py")
        .map(|folder| format!("{}.py", file_name(folder)));
    package.unwrap_or_else(|| file_name(&lower).to_string())
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_test_stem(stem: &str) -> bool {
    stem.starts_with("test_") || stem.ends_with("_test")
}

fn is_test_file(path: &str) -> bool {
    split_py_path(path).is_some_and(|(_, stem, ext)| ext == "py" && is_test_stem(stem))
}

pub(super) fn is_root_project_document(path: &str) -> bool {
    if path.contains('/') {
        return false;
    }
    let (stem, ext) = match path.rsplit_once('.') {
        Some((stem, ext)) => (stem, Some(ext)),
        None => (path, None),
    };
    let stem = stem.to_ascii_lowercase();
    ROOT_DOC_STEMS.contains(&stem.as_str())
        && match ext {
            Some(ext) => ROOT_DOC_EXTS.contains(&ext),
            None => true,
        }
}

fn classify_path(path: &Path) -> PyPath {
    let Some(norm) = normalize_utf8_path(path) else {
        return PyPath::Unowned(normalize_cheap_path(path));
    };
    if !has_only_normal_components(&norm) || norm.chars().any(char::is_control) {
        return PyPath::Unowned(norm);
    }
    if is_packaging_or_bump_script(Path::new(&norm)) {
        return PyPath::Unowned(norm);
    }
    let name = file_name(&norm);
    let lower_name = name.to_ascii_lowercase();
    if lower_name == "cmakelists.txt"
        || (lower_name.ends_with(".txt")
            && (lower_name.contains("requirements") || lower_name.contains("constraints")))
    {
        return PyPath::Unowned(norm);
    }
    if is_git_ignore_file(Path::new(&norm)) {
        return PyPath::CheapDocs;
    }
    if is_root_project_document(&norm) {
        return PyPath::CheapDocs;
    }
    if let Some((dir, stem, ext)) = split_py_path(&norm)
        && ext == "py"
    {
        let shared_name = SHARED_NAMES
            .iter()
            .any(|&shared| name.eq_ignore_ascii_case(shared));
        let test_file = is_test_stem(stem);
        let in_test_dir = !dir.is_empty()
            && dir
                .split('/')
                .any(|segment| TEST_DIRS.iter().any(|&d| segment.eq_ignore_ascii_case(d)));
        if shared_name || (!test_file && in_test_dir) {
            return PyPath::Shared(norm);
        }
        return PyPath::Script(norm);
    }
    let cheap = is_non_code_cheap_path(Path::new(&norm));
    let is_root_cheap = !norm.contains('/') && norm != "docs" && norm != "packaging";
    let is_doc_ext = split_py_path(&norm).is_some_and(|(_, _, ext)| PY_DOC_EXTS.contains(&ext));
    if cheap && (is_root_cheap || is_doc_ext) {
        return PyPath::CheapDocs;
    }
    PyPath::Unowned(norm)
}

pub(super) fn only_cheap_docs(packet: &ImpactPacket) -> bool {
    !packet.changes.is_empty()
        && packet.changes.iter().all(|change| {
            let old_cheap = match &change.old_path {
                Some(old) => matches!(classify_path(old), PyPath::CheapDocs),
                None => true,
            };
            matches!(classify_path(&change.path), PyPath::CheapDocs) && old_cheap
        })
}

/// 0698: true when this planner takes `path` as a document or image. It only
/// words the result of a run; it plans nothing.
pub(super) fn is_cheap_document(path: &Path) -> bool {
    matches!(classify_path(path), PyPath::CheapDocs)
}

struct ScriptState {
    deleted: bool,
    present: bool,
}

struct Collected {
    unowned: Vec<String>,
    shared: Vec<String>,
    scripts: BTreeMap<String, ScriptState>,
    changed: BTreeSet<String>,
    rename_sources: BTreeSet<String>,
    rename_destinations: BTreeMap<String, Vec<Option<String>>>,
}

fn missing_on_disk(repo_root: &Path, path: &str) -> bool {
    match std::fs::symlink_metadata(repo_root.join(path)) {
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        Ok(_) => false,
    }
}

fn collect(packet: &ImpactPacket, repo_root: &Path) -> Collected {
    let mut unowned: BTreeSet<String> = BTreeSet::new();
    let mut shared: BTreeSet<String> = BTreeSet::new();
    let mut saw_deleted: BTreeMap<String, bool> = BTreeMap::new();
    let mut changed: BTreeSet<String> = BTreeSet::new();
    let mut rename_sources: BTreeSet<String> = BTreeSet::new();
    let mut rename_destinations: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
    for change in &packet.changes {
        let new_path = classify_path(&change.path);
        let new_norm = match &new_path {
            PyPath::Script(path) | PyPath::Shared(path) | PyPath::Unowned(path) => {
                Some(path.clone())
            }
            PyPath::CheapDocs => normalize_utf8_path(&change.path),
        };
        if let Some(path) = new_norm {
            changed.insert(path);
        }
        if let Some(old_path) = &change.old_path {
            let old_class = classify_path(old_path);
            let old_norm = match &old_class {
                PyPath::Script(path) | PyPath::Shared(path) | PyPath::Unowned(path) => {
                    Some(path.clone())
                }
                PyPath::CheapDocs => normalize_utf8_path(old_path),
            };
            if let Some(path) = old_norm {
                changed.insert(path);
            }
            match old_class {
                PyPath::Script(old) => {
                    let destination = match &new_path {
                        PyPath::Script(path) => Some(path.clone()),
                        _ => None,
                    };
                    rename_sources.insert(old.clone());
                    rename_destinations
                        .entry(old)
                        .or_default()
                        .push(destination);
                }
                PyPath::Shared(old) => {
                    shared.insert(old);
                }
                PyPath::Unowned(old) => {
                    unowned.insert(old);
                }
                PyPath::CheapDocs => {}
            }
        }
        match new_path {
            PyPath::Script(path) => {
                *saw_deleted.entry(path).or_insert(false) |= change.status == "Deleted";
            }
            PyPath::Shared(path) => {
                shared.insert(path);
            }
            PyPath::Unowned(path) => {
                unowned.insert(path);
            }
            PyPath::CheapDocs => {}
        }
    }
    let scripts: BTreeMap<String, ScriptState> = saw_deleted
        .into_iter()
        .map(|(path, saw)| {
            let deleted = saw && missing_on_disk(repo_root, &path);
            let present = is_regular_file_within(repo_root, &path);
            (path, ScriptState { deleted, present })
        })
        .collect();
    Collected {
        unowned: unowned.into_iter().collect(),
        shared: shared.into_iter().collect(),
        scripts,
        changed,
        rename_sources,
        rename_destinations,
    }
}

fn under(folder: &str, child: &str) -> String {
    if folder.is_empty() {
        child.to_string()
    } else if child.is_empty() {
        folder.to_string()
    } else {
        format!("{folder}/{child}")
    }
}

fn twin_exists(repo_root: &Path, rel: &str, changed: &BTreeSet<String>) -> bool {
    if changed.contains(rel) {
        return true;
    }
    match std::fs::symlink_metadata(repo_root.join(rel)) {
        Ok(meta) => !meta.file_type().is_dir(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

fn convention_tests(script: &str, repo_root: &Path, changed: &BTreeSet<String>) -> Vec<String> {
    let Some((dir, stem, _)) = split_py_path(script) else {
        return Vec::new();
    };
    let m = if dir == "src" {
        ""
    } else if let Some(rest) = dir.strip_prefix("src/") {
        rest
    } else {
        dir
    };
    let mut folders = vec![
        dir.to_string(),
        under(dir, "tests"),
        under(dir, "test"),
        under("tests", m),
        under("test", m),
    ];
    folders.sort();
    folders.dedup();
    let module_file = format!("{stem}.py");
    let twin_root = under(m, &module_file);
    let twin_src = under("src", &twin_root);
    if twin_exists(repo_root, &twin_root, changed) && twin_exists(repo_root, &twin_src, changed) {
        let root_tests = under("tests", m);
        let root_test = under("test", m);
        folders.retain(|folder| folder != &root_tests && folder != &root_test);
    }
    let prefixed = format!("test_{stem}.py");
    let suffixed = format!("{stem}_test.py");
    let mut found: BTreeSet<String> = BTreeSet::new();
    for folder in &folders {
        for name in [prefixed.as_str(), suffixed.as_str()] {
            let candidate = under(folder, name);
            if is_regular_file_within(repo_root, &candidate) {
                found.insert(candidate);
            }
        }
    }
    found.into_iter().collect()
}

/// Tests of `script` under a root `tests/` or `test/` with leading folders of
/// its path left out; the longest remaining path that has one wins.
fn shortened_tests(script: &str, repo_root: &Path) -> Vec<String> {
    let Some((dir, stem, _)) = split_py_path(script) else {
        return Vec::new();
    };
    let mut rest = match dir {
        "src" => "",
        _ => dir.strip_prefix("src/").unwrap_or(dir),
    };
    let names = [format!("test_{stem}.py"), format!("{stem}_test.py")];
    while !rest.is_empty() {
        rest = rest.split_once('/').map_or("", |(_, tail)| tail);
        let mut found: Vec<String> = Vec::new();
        for top in TEST_DIRS {
            let folder = under(top, rest);
            for name in &names {
                let candidate = under(&folder, name);
                if is_regular_file_within(repo_root, &candidate) {
                    found.push(candidate);
                }
            }
        }
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Another module of the project with the name of `script`. The path that
/// `script` was moved from does not count.
fn other_module(
    script: &str,
    files: &ModuleFiles,
    collected: &Collected,
    repo_root: &Path,
) -> Option<String> {
    let name = module_file(script);
    let changed = collected
        .changed
        .iter()
        .filter(|path| module_file(path) == name);
    let moved_from = |path: &str| {
        collected
            .rename_destinations
            .get(path)
            .is_some_and(|to| to.iter().any(|dest| dest.as_deref() == Some(script)))
            && missing_on_disk(repo_root, path)
    };
    files
        .get(&name)
        .into_iter()
        .flatten()
        .chain(changed)
        .find(|path| {
            path.as_str() != script
                && !moved_from(path)
                && !is_skipped_file(repo_root, Path::new(path))
        })
        .cloned()
}

fn select_tests(collected: &Collected, repo_root: &Path) -> Result<Vec<String>, String> {
    let mut tests: BTreeSet<String> = BTreeSet::new();
    let mut uncovered: BTreeSet<String> = BTreeSet::new();
    // Walked once, and only when a shortened path holds a candidate.
    let walked: OnceCell<Option<ModuleFiles>> = OnceCell::new();
    let mut namesakes: BTreeMap<String, String> = BTreeMap::new();
    let mut module_tests = |script: &str| {
        let found = convention_tests(script, repo_root, &collected.changed);
        if !found.is_empty() {
            return found;
        }
        let shortened = shortened_tests(script, repo_root);
        if shortened.is_empty() {
            return shortened;
        }
        let Some(files) = walked.get_or_init(|| module_files_within(repo_root, MAX_WALK_ENTRIES))
        else {
            return Vec::new();
        };
        match other_module(script, files, collected, repo_root) {
            Some(other) => {
                namesakes.insert(script.to_string(), other);
                Vec::new()
            }
            None => shortened,
        }
    };
    for (path, state) in &collected.scripts {
        if is_test_file(path) {
            if state.present {
                tests.insert(path.clone());
            }
            tests.extend(convention_tests(path, repo_root, &collected.changed));
        } else {
            let candidates = module_tests(path);
            if candidates.is_empty() {
                uncovered.insert(path.clone());
            } else {
                tests.extend(candidates);
            }
        }
    }
    for old in &collected.rename_sources {
        if is_test_file(old) {
            tests.extend(convention_tests(old, repo_root, &collected.changed));
            continue;
        }
        let candidates = module_tests(old);
        if candidates.is_empty() {
            let kept = collected
                .rename_destinations
                .get(old)
                .is_some_and(|destinations| {
                    !destinations.is_empty()
                        && destinations.iter().all(|destination| {
                            destination.as_deref().is_some_and(|dest| {
                                !is_test_file(dest)
                                    && collected
                                        .scripts
                                        .get(dest)
                                        .is_some_and(|state| state.present)
                            })
                        })
                });
            if !kept {
                uncovered.insert(old.clone());
            }
        } else {
            tests.extend(candidates);
        }
    }
    if uncovered.is_empty() && !tests.is_empty() {
        return Ok(tests.into_iter().collect());
    }
    let mut shared_names: BTreeMap<String, String> = BTreeMap::new();
    for path in &uncovered {
        if let Some(other) = namesakes.get(path) {
            let other = escape_control_chars(other);
            shared_names
                .entry(file_name(path).to_lowercase())
                .or_insert_with(|| format!("{path} and {other} share the name"));
        }
    }
    let shared_note = if shared_names.is_empty() {
        String::new()
    } else {
        let phrases: Vec<String> = shared_names.into_values().collect();
        format!("; {}", list_text(&phrases))
    };
    let listed: Vec<String> = if uncovered.is_empty() {
        let mut listed: BTreeSet<String> = collected.scripts.keys().cloned().collect();
        listed.extend(
            collected
                .rename_sources
                .iter()
                .filter(|old| !is_test_file(old.as_str()))
                .cloned(),
        );
        if listed.is_empty() {
            listed.extend(collected.rename_sources.iter().cloned());
        }
        listed.into_iter().collect()
    } else {
        uncovered.into_iter().collect()
    };
    let list = if listed.is_empty() {
        "(none)".to_string()
    } else {
        list_text(&listed)
    };
    Err(format!(
        "no Python test found by name convention ({CONVENTION}) for: {list}{shared_note}; {REMEDY}"
    ))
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

fn has_bang_segment(path: &str) -> bool {
    path.split('/').any(|segment| segment.starts_with('!'))
}

fn has_special_chars(path: &str) -> bool {
    path.chars().any(|ch| SPECIAL_CHARS.contains(&ch))
        || path.contains("::")
        || has_bang_segment(path)
}

fn render_arg(path: &str) -> Option<String> {
    if path.chars().any(char::is_control) {
        return None;
    }
    let arg = if path.starts_with('-') || path.starts_with('@') {
        format!("./{path}")
    } else {
        path.to_string()
    };
    shlex::try_quote(&arg)
        .ok()
        .map(std::borrow::Cow::into_owned)
}

pub(super) fn plan_fast_steps(
    packet: &ImpactPacket,
    repo_root: &Path,
) -> Result<Vec<VerificationStep>, String> {
    if !has_marker(repo_root) {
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
            "changed path(s) cannot be shell-quoted: {list}; {REMEDY}"
        ));
    }
    let collected = collect(packet, repo_root);
    if !collected.unowned.is_empty() {
        let list = list_text(&collected.unowned);
        return Err(format!(
            "changed path(s) outside what fast scope covers on a Python project: {list}; {REMEDY}"
        ));
    }
    if !collected.shared.is_empty() {
        let list = list_text(&collected.shared);
        return Err(format!(
            "changed Python file(s) that can affect many tests, which fast scope cannot select: {list}; {REMEDY}"
        ));
    }
    let special: BTreeSet<String> = collected
        .scripts
        .keys()
        .chain(collected.rename_sources.iter())
        .filter(|path| has_special_chars(path.as_str()))
        .cloned()
        .collect();
    if !special.is_empty() {
        let listed: Vec<String> = special.into_iter().collect();
        let list = list_text(&listed);
        return Err(format!(
            "changed path(s) contain characters that pytest or the command line may treat specially: {list}; {REMEDY}"
        ));
    }
    let missing: Vec<String> = collected
        .scripts
        .iter()
        .filter(|(_, state)| !state.present && !state.deleted)
        .map(|(path, _)| path.clone())
        .collect();
    if !missing.is_empty() {
        let list = list_text(&missing);
        return Err(format!(
            "changed Python file(s) not found on disk: {list}; {REMEDY}"
        ));
    }
    let tests = select_tests(&collected, repo_root)?;
    let mut by_lower: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for test in &tests {
        by_lower
            .entry(test.to_lowercase())
            .or_default()
            .push(test.clone());
    }
    let mut colliding: BTreeSet<String> = BTreeSet::new();
    for members in by_lower.values() {
        if members.len() > 1 {
            colliding.extend(members.iter().cloned());
        }
    }
    if !colliding.is_empty() {
        let listed: Vec<String> = colliding.into_iter().collect();
        let list = list_text(&listed);
        return Err(format!(
            "selected test files differ only in letter case: {list}; {REMEDY}"
        ));
    }
    let mut args: Vec<String> = Vec::with_capacity(tests.len());
    let mut unquotable: BTreeSet<String> = BTreeSet::new();
    for test in &tests {
        match render_arg(test) {
            Some(arg) => args.push(arg),
            None => {
                unquotable.insert(escape_control_chars(test));
            }
        }
    }
    if !unquotable.is_empty() {
        let listed: Vec<String> = unquotable.into_iter().collect();
        let list = list_text(&listed);
        return Err(format!(
            "changed path(s) cannot be shell-quoted: {list}; {REMEDY}"
        ));
    }
    let test_args = args.join(" ");
    let count = tests.len();
    let bytes = test_args.len();
    if bytes > MAX_ARG_BYTES {
        return Err(format!(
            "too many changed files to pass on one command line ({count} files, {bytes} bytes of arguments, limit {MAX_ARG_BYTES}); {REMEDY}"
        ));
    }
    let mut step = VerificationStep {
        command: format!("{PYTEST_PREFIX} {test_args}"),
        timeout_secs: TEST_TIMEOUT_SECS,
        description: format!("Scoped: pytest on {count} test file(s) by name convention"),
        shell: false,
        budget_source: None,
    };
    crate::verify::runner::stamp_auto_budget(&mut step, None);
    Ok(vec![step])
}
