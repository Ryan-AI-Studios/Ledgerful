//! Node fast planner (0696): `node --test` on the test files of the changed
//! `.js`, `.cjs` and `.mjs` files. Selection is by file name from the changed
//! paths and the files on disk: beside a source file, in the matching folder
//! under `test/` (0846) or `tests/`, and in `__tests__` beside it (0856). It reads
//! `package.json` once, to prove the project's `test` script is exactly `node --test`; it never reads any other
//! file's content, never runs a package manager and never uses the test index.
//! CI proves the planned commands and refusals, never node's execution. A
//! project whose script is Vitest, Mocha or Jest has its own rules (0700, 0701,
//! 0702).

use super::VerificationStep;
use super::deno::{
    MAX_ARG_BYTES, has_only_normal_components, is_regular_file_within, list_text,
    normalize_utf8_path,
};
use super::non_code::{
    is_git_ignore_file, is_non_code_cheap_path, is_packaging_or_bump_script, normalize_cheap_path,
};
use super::python::{FOREIGN_MARKERS, MANIFEST_NAMES, MARKERS, is_root_project_document};
use crate::impact::packet::ImpactPacket;
use crate::platform::repository::{DetectionEvidence, RepositoryProfile};
use crate::verify::runner_evidence::{
    VITEST_ENTRY, VitestRelease, is_safe_path, mocha_settings_gate, vitest_flag_list,
    vitest_project_gate,
};
use crate::verify::timeouts::DEFAULT_AUTO_TIMEOUT_SECS;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

mod jest;
mod mocha;

const NODE_TEST_COMMAND: &str = "node --test";
const TEST_TIMEOUT_SECS: u64 = DEFAULT_AUTO_TIMEOUT_SECS;
const MAX_MANIFEST_BYTES: u64 = 1_048_576;
const SCRIPT_EXTS: &[&str] = &["js", "cjs", "mjs"];
const MANIFEST_BASE_NAMES: &[&str] = &[
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];
const NODE_DOC_EXTS: &[&str] = &[
    "md", "mdx", "rst", "adoc", "png", "jpg", "jpeg", "gif", "svg", "webp",
];
const REMEDY: &str = concat!(
    own_checks_remedy!(),
    " (the automatic plan of `ledgerful verify --scope full` runs at most the package.json scripts lint, test:ci, test and build, `test` only when there is no test:ci and it is exactly `node --test`, `vitest run`, `mocha` or `jest`; none if package.json cannot be parsed or the package manager is ambiguous)"
);

/// True when the entry exists and is not a directory, or cannot be inspected
/// for any reason other than being absent (the fail-closed rule of 0692).
fn is_blocking_entry(repo_root: &Path, name: &str) -> bool {
    match std::fs::symlink_metadata(repo_root.join(name)) {
        Ok(meta) => !meta.file_type().is_dir(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Any Python marker, any foreign marker (Node owns none of them) or any
/// manifest name of another ecosystem at the root keeps the repository
/// unselected.
fn has_blocking_entry(repo_root: &Path) -> bool {
    let manifests = MANIFEST_NAMES
        .iter()
        .filter(|name| **name != "package.json");
    MARKERS
        .iter()
        .chain(FOREIGN_MARKERS.iter())
        .chain(manifests)
        .any(|&name| is_blocking_entry(repo_root, name))
}

pub(super) fn is_node_only_project(profile: &RepositoryProfile, repo_root: &Path) -> bool {
    (profile.node.is_some()
        || profile
            .evidence
            .contains(&DetectionEvidence::FoundPackageJson))
        && profile.rust.is_none()
        && profile.deno.is_none()
        && profile.evidence.iter().all(|item| {
            matches!(
                item,
                DetectionEvidence::FoundPackageJson | DetectionEvidence::FoundLockfile(_)
            )
        })
        && is_regular_file_within(repo_root, "package.json")
        && !has_blocking_entry(repo_root)
}

enum NodePath {
    Test(String),
    Source(String),
    Manifest(String),
    CheapDocs,
    Unowned(String),
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn split_name(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then_some((stem, ext))
}

/// The stem of a `.js`, `.cjs` or `.mjs` file name (lower-case extension).
fn script_stem(name: &str) -> Option<&str> {
    let (stem, ext) = split_name(name)?;
    SCRIPT_EXTS.contains(&ext).then_some(stem)
}

/// Node's own naming for a test file (host-observed, 0696 spec D2): a stem
/// `test`, `test-*`, `*.test`, `*-test` or `*_test`, or any file under a
/// folder named exactly `test`.
fn is_test_path(norm: &str, stem: &str) -> bool {
    stem == "test"
        || stem.starts_with("test-")
        || stem.ends_with(".test")
        || stem.ends_with("-test")
        || stem.ends_with("_test")
        || directory_of(norm)
            .split('/')
            .any(|segment| segment == "test")
}

fn classify_path(path: &Path) -> NodePath {
    let Some(norm) = normalize_utf8_path(path) else {
        return NodePath::Unowned(normalize_cheap_path(path));
    };
    if !has_only_normal_components(&norm) || norm.chars().any(char::is_control) {
        return NodePath::Unowned(norm);
    }
    if is_packaging_or_bump_script(Path::new(&norm)) {
        return NodePath::Unowned(norm);
    }
    if is_git_ignore_file(Path::new(&norm)) {
        return NodePath::CheapDocs;
    }
    if is_root_project_document(&norm) {
        return NodePath::CheapDocs;
    }
    if norm
        .split('/')
        .any(|segment| segment == "node_modules" || segment.starts_with('.'))
    {
        return NodePath::Unowned(norm);
    }
    let name = file_name(&norm);
    if MANIFEST_BASE_NAMES.contains(&name) {
        return NodePath::Manifest(norm);
    }
    if let Some(stem) = script_stem(name) {
        return if is_test_path(&norm, stem) {
            NodePath::Test(norm)
        } else {
            NodePath::Source(norm)
        };
    }
    let in_root = !norm.contains('/') && norm != "docs";
    let is_doc_ext = split_name(name).is_some_and(|(_, ext)| NODE_DOC_EXTS.contains(&ext));
    if is_non_code_cheap_path(Path::new(&norm)) && (in_root || is_doc_ext) {
        return NodePath::CheapDocs;
    }
    NodePath::Unowned(norm)
}

/// 0705: true when every change, and every rename source, is a document or an
/// image by this planner's own rule. A packet with no changes is not "documents only".
pub(super) fn only_cheap_docs(packet: &ImpactPacket) -> bool {
    !packet.changes.is_empty()
        && packet.changes.iter().all(|change| {
            let old_cheap = match &change.old_path {
                Some(old) => matches!(classify_path(old), NodePath::CheapDocs),
                None => true,
            };
            matches!(classify_path(&change.path), NodePath::CheapDocs) && old_cheap
        })
}

/// 0705: true when this planner takes `path` as a document or image. It gates the
/// zero-step arm and words the result of a run; it plans nothing.
pub(super) fn is_cheap_document(path: &Path) -> bool {
    matches!(classify_path(path), NodePath::CheapDocs)
}

struct Collected {
    unowned: BTreeSet<String>,
    manifests: BTreeSet<String>,
    tests: BTreeSet<String>,
    sources: BTreeSet<String>,
}

/// New paths select tests; an old path (rename source) is only checked for
/// `Unowned` and `Manifest`.
fn collect(packet: &ImpactPacket) -> Collected {
    let mut collected = Collected {
        unowned: BTreeSet::new(),
        manifests: BTreeSet::new(),
        tests: BTreeSet::new(),
        sources: BTreeSet::new(),
    };
    for change in &packet.changes {
        match classify_path(&change.path) {
            NodePath::Test(norm) => {
                collected.tests.insert(norm);
            }
            NodePath::Source(norm) => {
                collected.sources.insert(norm);
            }
            NodePath::Manifest(norm) => {
                collected.manifests.insert(norm);
            }
            NodePath::Unowned(norm) => {
                collected.unowned.insert(norm);
            }
            NodePath::CheapDocs => {}
        }
        if let Some(old) = &change.old_path {
            match classify_path(old) {
                NodePath::Manifest(norm) => {
                    collected.manifests.insert(norm);
                }
                NodePath::Unowned(norm) => {
                    collected.unowned.insert(norm);
                }
                NodePath::Test(_) | NodePath::Source(_) | NodePath::CheapDocs => {}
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

/// True when any folder on the path below the root (the file's own folder and
/// every ancestor, the root excluded) has a `package.json` entry of any kind,
/// or an entry that cannot be inspected.
fn in_nested_package(repo_root: &Path, dir: &str) -> bool {
    let mut prefix = String::new();
    for segment in dir.split('/').filter(|segment| !segment.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(segment);
        match std::fs::symlink_metadata(repo_root.join(format!("{prefix}/package.json"))) {
            Ok(_) => return true,
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return true,
            Err(_) => {}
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

/// The names of the regular files (not symbolic links) in a folder, from one
/// complete listing. Any failure, including an `Err` item while iterating,
/// is `None`. A regular file whose name is not UTF-8 is left out (it cannot
/// equal a test name); nothing else is skipped.
fn folder_files(repo_root: &Path, dir: &str) -> Option<BTreeSet<String>> {
    let path = real_directory(repo_root, dir)?;
    let entries = std::fs::read_dir(&path).ok()?;
    let mut names = BTreeSet::new();
    for entry in entries {
        let entry = entry.ok()?;
        let kind = entry.file_type().ok()?;
        if !kind.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            names.insert(name.to_string());
        }
    }
    Some(names)
}

/// The twelve test names beside a source file: exact names, compared against a
/// directory listing (never an existence check, which is case-insensitive on
/// some file systems).
fn sibling_names(stem: &str) -> Vec<String> {
    let mut names = Vec::new();
    for ext in SCRIPT_EXTS {
        names.push(format!("{stem}.test.{ext}"));
        names.push(format!("{stem}-test.{ext}"));
        names.push(format!("{stem}_test.{ext}"));
        names.push(format!("test-{stem}.{ext}"));
    }
    names
}

/// The names in the mirror folder under `test/` (0846): Node runs every script
/// there, so also `<name>.spec.<e>` and the plain `<name>.<e>`.
fn mirror_names(stem: &str) -> Vec<String> {
    let mut names = sibling_names(stem);
    for ext in SCRIPT_EXTS {
        names.push(format!("{stem}.spec.{ext}"));
        names.push(format!("{stem}.{ext}"));
    }
    names
}

fn join_dir(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// The spelling of a folder in a refusal: `.` or `./<dir>`.
fn folder_arg(dir: &str) -> String {
    if dir.is_empty() {
        ".".to_string()
    } else {
        format!("./{dir}")
    }
}

/// `test/<dir>`, with one leading `src` or `lib` folder left out.
fn mirror_directory(dir: &str) -> String {
    mirror_under("test", dir)
}

/// `<base>/<dir>`, with one leading `src` or `lib` folder left out.
fn mirror_under(base: &str, dir: &str) -> String {
    let rest = match dir.split_once('/') {
        Some(("src" | "lib", rest)) => rest,
        None if matches!(dir, "src" | "lib") => "",
        _ => dir,
    };
    if rest.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{rest}")
    }
}

/// The further folders where `node --test` takes the names it accepts beside a
/// source (0856): the matching folder under `tests/` and `__tests__` beside the
/// source. A source below the root `tests` folder gets no mirror in it, and one
/// in a `__tests__` folder gets no further `__tests__`.
fn extra_test_folders(dir: &str) -> Vec<String> {
    let mut folders = Vec::new();
    if dir.split('/').next() != Some("tests") {
        folders.push(mirror_under("tests", dir));
    }
    if file_name(dir) != "__tests__" {
        folders.push(join_dir(dir, "__tests__"));
    }
    folders
}

/// Every folder outside the source's own that `node --test` planning lists.
fn node_mirror_folders(dir: &str) -> Vec<String> {
    let mut folders = vec![mirror_directory(dir)];
    folders.extend(extra_test_folders(dir));
    folders
}

/// The files of a mirror folder whose every segment is spelled as on disk: a
/// lookup alone would take `Test` for `test` on Windows. A missing folder or a
/// link has none; `None` when a folder cannot be listed.
fn mirror_files(root: &Path, dir: &str) -> Option<BTreeSet<String>> {
    let mut current = root.to_path_buf();
    for segment in dir.split('/') {
        let mut is_folder = false;
        for entry in std::fs::read_dir(&current).ok()? {
            let entry = entry.ok()?;
            if entry.file_name() == *segment {
                is_folder = entry.file_type().ok()?.is_dir();
                break;
            }
        }
        if !is_folder {
            return Some(BTreeSet::new());
        }
        current.push(segment);
    }
    folder_files(root, dir)
}

const UNLISTABLE_MIRRORS: &str = "matching test folder(s) that could not be listed";

/// The files of the folders of changed sources and of their other test folders,
/// by folder. Such a folder in a nested package is not listed.
struct Listings {
    folders: BTreeMap<String, BTreeSet<String>>,
    unreadable: BTreeSet<String>,
    unreadable_mirrors: BTreeSet<String>,
}

/// The source folders and their mirror folders under `test/`.
fn list_sources_and_mirrors(root: &Path, sources: &BTreeSet<String>) -> Listings {
    list_folders(root, sources, |dir| vec![mirror_directory(dir)])
}

fn list_folders(
    root: &Path,
    sources: &BTreeSet<String>,
    mirrors_of: fn(&str) -> Vec<String>,
) -> Listings {
    let mut listings = Listings {
        folders: BTreeMap::new(),
        unreadable: BTreeSet::new(),
        unreadable_mirrors: BTreeSet::new(),
    };
    for source in sources {
        let dir = directory_of(source.as_str());
        match folder_files(root, dir) {
            Some(names) => {
                listings.folders.insert(dir.to_string(), names);
            }
            None => {
                listings.unreadable.insert(folder_arg(dir));
            }
        }
        for mirror in mirrors_of(dir) {
            if listings.folders.contains_key(&mirror) {
                continue;
            }
            match mirror_files(root, &mirror) {
                Some(names) => {
                    if !in_nested_package(root, &mirror) {
                        listings.folders.insert(mirror, names);
                    }
                }
                None => {
                    listings.unreadable_mirrors.insert(folder_arg(&mirror));
                }
            }
        }
    }
    listings
}

struct ProjectScripts {
    test: Option<String>,
    lifecycle: bool,
    mocha_key: bool,
}

/// Reads the root `package.json` once: a regular file of at most 1 MiB that is
/// UTF-8 JSON holding an object. Any failure is `None`.
fn read_project_scripts(repo_root: &Path) -> Option<ProjectScripts> {
    if !is_regular_file_within(repo_root, "package.json") {
        return None;
    }
    let file = std::fs::File::open(repo_root.join("package.json")).ok()?;
    let mut buffer = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut buffer)
        .ok()?;
    if buffer.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    let text = String::from_utf8(buffer).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let object = value.as_object()?;
    let scripts = object.get("scripts").and_then(serde_json::Value::as_object);
    let test = scripts
        .and_then(|map| map.get("test"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let lifecycle =
        scripts.is_some_and(|map| map.contains_key("pretest") || map.contains_key("posttest"));
    let mocha_key = object.contains_key("mocha");
    Some(ProjectScripts {
        test,
        lifecycle,
        mocha_key,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Host {
    Windows,
    Linux,
    Other,
}

impl Host {
    fn current() -> Host {
        if cfg!(windows) {
            Host::Windows
        } else if cfg!(target_os = "linux") {
            Host::Linux
        } else {
            Host::Other
        }
    }
}

pub(super) fn plan_fast_steps(
    packet: &ImpactPacket,
    repo_root: &Path,
) -> Result<Vec<VerificationStep>, String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mocha_options = std::env::var_os("MOCHA_OPTIONS");
    plan_fast_steps_for_host(
        packet,
        repo_root,
        Host::current(),
        &cwd,
        mocha_options.as_deref(),
    )
}

/// 0701: the planner with the host and the launch folder as parameters, so a test can plan for both hosts and from a nested folder.
pub(super) fn plan_fast_steps_for_host(
    packet: &ImpactPacket,
    repo_root: &Path,
    host: Host,
    cwd: &Path,
    mocha_options: Option<&std::ffi::OsStr>,
) -> Result<Vec<VerificationStep>, String> {
    let Some(project) = read_project_scripts(repo_root) else {
        return Err(format!(
            "package.json could not be read as a JSON object of at most 1 MiB, so fast scope cannot tell which test files cover a change; {REMEDY}"
        ));
    };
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
    let script = project.test.as_deref().map(str::trim);
    let vitest = script.is_some_and(|text| VITEST_SCRIPTS.contains(&text));
    let mocha = script == Some(MOCHA_SCRIPT);
    let jest = script == Some(JEST_SCRIPT);
    if !vitest && !mocha && !jest && script != Some(NODE_TEST_COMMAND) {
        return Err(format!(
            "package.json has no `test` script, or it is the npm placeholder or anything other than exactly `node --test`, `vitest run`, `vitest`, `mocha` or `jest`, so fast scope cannot tell which test files cover a change; {REMEDY}"
        ));
    }
    if project.lifecycle {
        return Err(format!(
            "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `node --test`, `vitest run`, `vitest`, `mocha` or `jest` run would skip; {REMEDY}"
        ));
    }
    if vitest {
        return plan_vitest_steps(packet, repo_root, host == Host::Windows, cwd);
    }
    if mocha {
        return mocha::plan_mocha_steps(packet, repo_root, host, cwd, mocha_options);
    }
    if jest {
        return jest::plan_jest_steps(packet, repo_root, host, cwd);
    }
    let collected = collect(packet);
    if !collected.unowned.is_empty() {
        let list = listed(&collected.unowned);
        return Err(format!(
            "changed path(s) outside what fast scope covers on a Node project: {list}; {REMEDY}"
        ));
    }
    if !collected.manifests.is_empty() {
        let list = listed(&collected.manifests);
        return Err(format!(
            "changed package manifest or lockfile(s) that can change which tests run or what they load, which fast scope cannot judge: {list}; {REMEDY}"
        ));
    }
    let special: BTreeSet<String> = collected
        .tests
        .iter()
        .chain(collected.sources.iter())
        .filter(|path| !is_safe_path(path.as_str()))
        .cloned()
        .collect();
    if !special.is_empty() {
        let list = listed(&special);
        return Err(format!(
            "changed Node path(s) contain characters that node or the command line may treat specially: {list}; {REMEDY}"
        ));
    }
    let nested: BTreeSet<String> = collected
        .tests
        .iter()
        .chain(collected.sources.iter())
        .filter(|path| in_nested_package(repo_root, directory_of(path.as_str())))
        .cloned()
        .collect();
    if !nested.is_empty() {
        let list = listed(&nested);
        return Err(format!(
            "changed Node file(s) in or below a folder that has its own package.json entry (a nested package; a symbolic link or an entry that cannot be inspected counts too), which fast scope does not plan: {list}; {REMEDY}"
        ));
    }
    let Listings {
        folders: listings,
        unreadable,
        unreadable_mirrors,
    } = list_folders(repo_root, &collected.sources, node_mirror_folders);
    if !unreadable.is_empty() {
        let list = listed(&unreadable);
        return Err(format!(
            "changed Node folder(s) not found or not readable on disk: {list}; {REMEDY}"
        ));
    }
    if !unreadable_mirrors.is_empty() {
        let list = listed(&unreadable_mirrors);
        return Err(format!("{UNLISTABLE_MIRRORS}: {list}; {REMEDY}"));
    }
    let mut selected: BTreeSet<String> = BTreeSet::new();
    selected.extend(
        collected
            .tests
            .iter()
            .filter(|path| is_regular_file_within(repo_root, path.as_str()))
            .cloned(),
    );
    let mut without_tests: BTreeSet<String> = BTreeSet::new();
    for source in &collected.sources {
        let dir = directory_of(source.as_str());
        let Some(stem) = script_stem(file_name(source.as_str())) else {
            continue;
        };
        let mut found = false;
        let mut places = vec![
            (dir.to_string(), sibling_names(stem)),
            (mirror_directory(dir), mirror_names(stem)),
        ];
        places.extend(
            extra_test_folders(dir)
                .into_iter()
                .map(|folder| (folder, sibling_names(stem))),
        );
        for (folder, candidates) in places {
            let Some(names) = listings.get(&folder) else {
                continue;
            };
            for name in candidates.iter().filter(|name| names.contains(*name)) {
                found = true;
                selected.insert(join_dir(&folder, name));
            }
        }
        if !found {
            without_tests.insert(source.clone());
        }
    }
    if !without_tests.is_empty() {
        let list = listed(&without_tests);
        return Err(format!(
            "no test file found for changed Node source file(s) (a test file is named <name>.test.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs, in the same folder, in its __tests__ folder, or in the matching folder under test/ or tests/; under test/, <name>.spec.js and <name>.js count too): {list}; {REMEDY}"
        ));
    }
    let args: Vec<&str> = selected.iter().map(String::as_str).collect();
    let joined = args.join(" ");
    let count = args.len();
    let bytes = joined.len();
    if bytes > MAX_ARG_BYTES {
        return Err(format!(
            "too many test files to pass on one command line ({count} files, {bytes} bytes of arguments, limit {MAX_ARG_BYTES}); {REMEDY}"
        ));
    }
    if args.is_empty() {
        return Err(format!(
            "no Node source or test file to run among the changed paths; {REMEDY}"
        ));
    }
    let mut step = VerificationStep {
        command: format!("{NODE_TEST_COMMAND} {joined}"),
        timeout_secs: TEST_TIMEOUT_SECS,
        description: format!("Scoped: node --test on {count} file(s)"),
        shell: false,
        budget_source: None,
    };
    crate::verify::runner::stamp_auto_budget(&mut step, None);
    Ok(vec![step])
}

const MOCHA_SCRIPT: &str = "mocha";
const JEST_SCRIPT: &str = "jest";
const VITEST_RUN_SCRIPT: &str = "vitest run";
const VITEST_SCRIPTS: [&str; 2] = [VITEST_RUN_SCRIPT, "vitest"];

/// 0878: true when the root `package.json` has a `test` script that the quick
/// check recognizes and that ends by itself, so the full plan may run it. Bare
/// `vitest` starts a watcher in a terminal and is not one. `mocha` is one only
/// without Mocha settings, which can ask for a watcher. `vitest run` overrides a
/// `watch` setting, and a Jest one fails the run while standard input is closed
/// (0700 trials), so neither needs that test.
pub(crate) fn test_script_ends_by_itself(repo_root: &Path) -> bool {
    let Some(project) = read_project_scripts(repo_root) else {
        return false;
    };
    match project.test.as_deref().map(str::trim) {
        Some(NODE_TEST_COMMAND | VITEST_RUN_SCRIPT | JEST_SCRIPT) => true,
        // The package manager starts the script at the root.
        Some(MOCHA_SCRIPT) => dunce::canonicalize(repo_root).is_ok_and(|root| {
            let options = std::env::var_os("MOCHA_OPTIONS");
            mocha_settings_gate(&root, &root, project.mocha_key, options.as_deref()).is_ok()
        }),
        _ => false,
    }
}
const MAX_RUNNER_FILES: usize = 4;
const RELATED_STEP_TIMEOUT_SECS: u64 = 100;
const RELATED_CODE_EXTS: [&str; 8] = ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"];

enum RelatedPath {
    Code(String),
    Config(String),
    Manifest(String),
    CheapDocs,
    Unowned(String),
}

/// A runner that finds the tests of one changed file itself.
struct RelatedRunner {
    display: &'static str,
    /// How a refusal names the settings files that `is_config` takes.
    settings: &'static str,
    is_config: fn(&str) -> bool,
    /// A settings file that is not a code file, such as `.babelrc`.
    is_data_config: fn(&str) -> bool,
    /// A path that is taken for a test, so its deletion needs no run.
    is_test: fn(&str) -> bool,
    /// The runner is planned only where file names ignore letter case.
    names_ignore_case: bool,
    /// A file that stands under the old name of a renamed one gets its own run.
    /// Otherwise it stops the check, like any renamed source.
    runs_file_under_old_name: bool,
}

static VITEST_RELATED: RelatedRunner = RelatedRunner {
    display: "Vitest",
    settings: "Vitest or Vite",
    is_config: is_vitest_config_name,
    is_data_config: |_| false,
    is_test: is_default_test_name,
    names_ignore_case: true,
    runs_file_under_old_name: false,
};

/// Vitest is planned only on Windows, whose file names ignore case, so
/// `Vitest.Config.ts` is the same settings file as `vitest.config.ts`.
pub(super) fn is_vitest_config_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some((stem, _ext)) = split_name(&lower) else {
        return false;
    };
    let parts: Vec<&str> = stem.split('.').collect();
    matches!(parts.as_slice(), ["vitest" | "vite", .., "config"])
        || matches!(
            parts.as_slice(),
            ["vitest", "workspace" | "projects" | "setup"]
        )
}

fn is_related_candidate(norm: &str) -> bool {
    has_only_normal_components(norm)
        && !norm.chars().any(char::is_control)
        && !is_packaging_or_bump_script(Path::new(norm))
        && !norm.split('/').any(|segment| segment.starts_with('.'))
        && split_name(file_name(norm)).is_some_and(|(_, ext)| RELATED_CODE_EXTS.contains(&ext))
}

/// Installed packages and declaration files.
fn is_related_excluded(norm: &str, runner: &RelatedRunner) -> bool {
    let name = if runner.names_ignore_case {
        norm.to_ascii_lowercase()
    } else {
        norm.to_string()
    };
    name.split('/').any(|segment| segment == "node_modules")
        || [".d.ts", ".d.mts", ".d.cts"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn is_data_config(norm: &str, runner: &RelatedRunner) -> bool {
    let name = file_name(norm);
    let folder = norm.strip_suffix(name).unwrap_or(norm);
    (runner.is_data_config)(name)
        && has_only_normal_components(norm)
        && !norm.chars().any(char::is_control)
        && !folder
            .split('/')
            .any(|segment| segment == "node_modules" || segment.starts_with('.'))
}

fn code_or_config(norm: String, runner: &RelatedRunner) -> RelatedPath {
    if is_related_excluded(&norm, runner) {
        RelatedPath::Unowned(norm)
    } else if (runner.is_config)(file_name(&norm)) {
        RelatedPath::Config(norm)
    } else {
        RelatedPath::Code(norm)
    }
}

fn classify_related_path(path: &Path, runner: &RelatedRunner) -> RelatedPath {
    match classify_path(path) {
        NodePath::CheapDocs => RelatedPath::CheapDocs,
        NodePath::Manifest(norm) => RelatedPath::Manifest(norm),
        NodePath::Test(norm) | NodePath::Source(norm) => code_or_config(norm, runner),
        NodePath::Unowned(norm) => {
            if is_related_candidate(&norm) {
                code_or_config(norm, runner)
            } else if is_data_config(&norm, runner) {
                RelatedPath::Config(norm)
            } else {
                RelatedPath::Unowned(norm)
            }
        }
    }
}

fn is_default_test_name(path: &str) -> bool {
    split_name(file_name(path))
        .is_some_and(|(stem, _ext)| stem.ends_with(".test") || stem.ends_with(".spec"))
}

fn vitest_command(file: &str, release: &VitestRelease, ordinal: usize) -> String {
    format!(
        "node {VITEST_ENTRY} related {file} {}",
        vitest_flag_list(release, ordinal as u32).join(" ")
    )
}

struct CollectedRelated {
    code: BTreeSet<String>,
    renamed_away: BTreeSet<String>,
    configs: BTreeSet<String>,
    manifests: BTreeSet<String>,
    unowned: BTreeSet<String>,
}

/// A backslash is part of a file name outside Windows, and the shared
/// normalisation would read it as a folder.
fn backslash_name(path: &Path) -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let text = path.to_string_lossy();
    text.contains('\\').then(|| text.into_owned())
}

fn collect_related(packet: &ImpactPacket, runner: &RelatedRunner) -> CollectedRelated {
    let mut collected = CollectedRelated {
        code: BTreeSet::new(),
        renamed_away: BTreeSet::new(),
        configs: BTreeSet::new(),
        manifests: BTreeSet::new(),
        unowned: BTreeSet::new(),
    };
    for change in &packet.changes {
        match classify_related_path(&change.path, runner) {
            RelatedPath::Code(norm) => {
                collected.code.insert(norm);
            }
            RelatedPath::Config(norm) => {
                collected.configs.insert(norm);
            }
            RelatedPath::Manifest(norm) => {
                collected.manifests.insert(norm);
            }
            RelatedPath::Unowned(norm) => {
                collected.unowned.insert(norm);
            }
            RelatedPath::CheapDocs => {}
        }
        if let Some(old) = &change.old_path {
            match classify_related_path(old, runner) {
                RelatedPath::Code(norm) => {
                    collected.renamed_away.insert(norm);
                }
                RelatedPath::Config(norm) => {
                    collected.configs.insert(norm);
                }
                RelatedPath::Manifest(norm) => {
                    collected.manifests.insert(norm);
                }
                RelatedPath::Unowned(norm) => {
                    collected.unowned.insert(norm);
                }
                RelatedPath::CheapDocs => {}
            }
        }
    }
    collected
}

fn absent_on_disk(root: &Path, path: &str) -> bool {
    matches!(
        std::fs::symlink_metadata(root.join(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// The changed files to run the related tests of, in path order.
fn select_related(
    packet: &ImpactPacket,
    root: &Path,
    runner: &RelatedRunner,
) -> Result<BTreeSet<String>, String> {
    let collected = collect_related(packet, runner);
    if !collected.unowned.is_empty() {
        let list = listed(&collected.unowned);
        return Err(format!(
            "changed path(s) outside what fast scope covers on a Node project: {list}; {REMEDY}"
        ));
    }
    if !collected.manifests.is_empty() {
        let list = listed(&collected.manifests);
        return Err(format!(
            "changed package manifest or lockfile(s) that can change which tests run or what they load, which fast scope cannot judge: {list}; {REMEDY}"
        ));
    }
    if !collected.configs.is_empty() {
        let list = listed(&collected.configs);
        return Err(format!(
            "changed {} configuration file(s) that change how every test runs, which fast scope cannot judge: {list}; {REMEDY}",
            runner.settings
        ));
    }
    let special: BTreeSet<String> = collected
        .code
        .iter()
        .chain(collected.renamed_away.iter())
        .filter(|path| !is_safe_path(path.as_str()))
        .cloned()
        .collect();
    if !special.is_empty() {
        let list = listed(&special);
        return Err(format!(
            "changed Node path(s) contain characters that node or the command line may treat specially: {list}; {REMEDY}"
        ));
    }
    let nested: BTreeSet<String> = collected
        .code
        .iter()
        .chain(collected.renamed_away.iter())
        .filter(|path| in_nested_package(root, directory_of(path.as_str())))
        .cloned()
        .collect();
    if !nested.is_empty() {
        let list = listed(&nested);
        return Err(format!(
            "changed Node file(s) in or below a folder that has its own package.json entry (a nested package; a symbolic link or an entry that cannot be inspected counts too), which fast scope does not plan: {list}; {REMEDY}"
        ));
    }
    let mut selected: BTreeSet<String> = BTreeSet::new();
    let mut missing: BTreeSet<String> = BTreeSet::new();
    for path in &collected.code {
        if is_regular_file_within(root, path.as_str()) {
            selected.insert(path.clone());
        } else if !(absent_on_disk(root, path.as_str()) && (runner.is_test)(path.as_str())) {
            missing.insert(path.clone());
        }
    }
    for path in &collected.renamed_away {
        if runner.runs_file_under_old_name && is_regular_file_within(root, path.as_str()) {
            selected.insert(path.clone());
        } else if !(absent_on_disk(root, path.as_str()) && (runner.is_test)(path.as_str())) {
            missing.insert(path.clone());
        }
    }
    if !missing.is_empty() {
        let list = listed(&missing);
        return Err(format!(
            "changed Node file(s) that are deleted, renamed away or not regular files, so {} cannot find the tests that import them: {list}; {REMEDY}",
            runner.display
        ));
    }
    if selected.len() > MAX_RUNNER_FILES {
        return Err(format!(
            "too many changed files for one {} run each ({} files, limit {MAX_RUNNER_FILES}); {REMEDY}",
            runner.display,
            selected.len()
        ));
    }
    if selected.is_empty() {
        return Err(format!(
            "no Node source or test file to run among the changed paths; {REMEDY}"
        ));
    }
    Ok(selected)
}

fn plan_vitest_steps(
    packet: &ImpactPacket,
    repo_root: &Path,
    host_windows: bool,
    cwd: &Path,
) -> Result<Vec<VerificationStep>, String> {
    let root = match dunce::canonicalize(repo_root) {
        Ok(root) => root,
        Err(_) => {
            let text = match vitest_project_gate(repo_root, cwd) {
                Err(text) => text,
                Ok(_) => "the repository root could not be resolved".to_string(),
            };
            return Err(format!("{text}; {REMEDY}"));
        }
    };
    let release = vitest_project_gate(&root, cwd).map_err(|text| format!("{text}; {REMEDY}"))?;
    let selected = select_related(packet, &root, &VITEST_RELATED)?;
    if !host_windows {
        return Err(format!(
            "fast scope plans Vitest only on a Windows host, the only host where it was observed; {REMEDY}"
        ));
    }
    let mut steps = Vec::with_capacity(selected.len());
    for (index, file) in selected.iter().enumerate() {
        let ordinal = index + 1;
        let mut step = VerificationStep {
            command: vitest_command(file, release, ordinal),
            timeout_secs: RELATED_STEP_TIMEOUT_SECS,
            description: format!("vitest related {file}"),
            shell: false,
            budget_source: None,
        };
        crate::verify::runner::stamp_auto_budget(&mut step, None);
        steps.push(step);
    }
    Ok(steps)
}
