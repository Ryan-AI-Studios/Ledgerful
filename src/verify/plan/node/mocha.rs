//! Mocha fast planner (0702): one Mocha run on the changed test files and on the
//! test files named after a changed source, beside it or in the matching folder
//! under `test/`. Selection reads names, never file content.

use super::{
    Host, NodePath, REMEDY, SCRIPT_EXTS, TEST_TIMEOUT_SECS, classify_path, directory_of, file_name,
    folder_arg, folder_files, in_nested_package, join_dir, listed, real_directory, script_stem,
};
use crate::impact::packet::ImpactPacket;
use crate::verify::plan::VerificationStep;
use crate::verify::plan::deno::{MAX_ARG_BYTES, is_regular_file_within};
use crate::verify::runner_evidence::{MOCHA_ENTRY, MOCHA_FLAGS, is_safe_path, mocha_project_gate};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;

/// The names this planner takes as Mocha tests. Mocha's own default would run
/// every file in `test`, helpers included, so another name there is refused.
fn is_mocha_test_stem(stem: &str) -> bool {
    stem == "test"
        || stem.starts_with("test-")
        || [".test", ".spec", "-test", "_test"]
            .iter()
            .any(|suffix| stem.ends_with(suffix))
}

fn is_in_test_folder(norm: &str) -> bool {
    directory_of(norm)
        .split('/')
        .any(|segment| segment == "test")
}

#[derive(Default)]
struct CollectedMocha {
    unowned: BTreeSet<String>,
    manifests: BTreeSet<String>,
    special: BTreeSet<String>,
    unclear: BTreeSet<String>,
    tests: BTreeSet<String>,
    sources: BTreeSet<String>,
}

impl CollectedMocha {
    fn code(&self) -> impl Iterator<Item = &String> {
        self.tests
            .iter()
            .chain(self.sources.iter())
            .chain(self.unclear.iter())
    }

    fn add_code(&mut self, norm: String) {
        let is_test = script_stem(file_name(&norm)).is_some_and(is_mocha_test_stem);
        if is_test {
            self.tests.insert(norm);
        } else if is_in_test_folder(&norm) {
            self.unclear.insert(norm);
        } else {
            self.sources.insert(norm);
        }
    }

    /// Every rule compares names exactly, so each code path is first spelled as
    /// on disk.
    fn respell(&mut self, root: &Path) {
        let mut paths = std::mem::take(&mut self.tests);
        paths.append(&mut self.sources);
        paths.append(&mut self.unclear);
        for path in paths {
            self.add_code(spelled_as_on_disk(root, &path));
        }
    }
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

/// New paths select tests; an old path (rename source) is only checked for
/// `Unowned`, `Manifest` and a backslash.
fn collect_mocha(packet: &ImpactPacket) -> CollectedMocha {
    let mut collected = CollectedMocha::default();
    for change in &packet.changes {
        let old = change.old_path.as_ref().map(|path| (path, false));
        for (path, is_new) in std::iter::once((&change.path, true)).chain(old) {
            if let Some(name) = backslash_name(path) {
                collected.special.insert(name);
                continue;
            }
            match classify_path(path) {
                NodePath::Unowned(norm) => {
                    collected.unowned.insert(norm);
                }
                NodePath::Manifest(norm) => {
                    collected.manifests.insert(norm);
                }
                NodePath::Test(norm) | NodePath::Source(norm) if is_new => {
                    collected.add_code(norm);
                }
                NodePath::Test(_) | NodePath::Source(_) | NodePath::CheapDocs => {}
            }
        }
    }
    collected
}

fn mocha_sibling_names(stem: &str) -> Vec<String> {
    let mut names = Vec::new();
    for ext in SCRIPT_EXTS {
        names.push(format!("{stem}.test.{ext}"));
        names.push(format!("{stem}.spec.{ext}"));
        names.push(format!("{stem}-test.{ext}"));
        names.push(format!("{stem}_test.{ext}"));
        names.push(format!("test-{stem}.{ext}"));
    }
    names
}

/// `test/<dir>`, with one leading `src` or `lib` folder left out.
fn mirror_directory(dir: &str) -> String {
    let rest = match dir.split_once('/') {
        Some(("src" | "lib", rest)) => rest,
        None if matches!(dir, "src" | "lib") => "",
        _ => dir,
    };
    if rest.is_empty() {
        "test".to_string()
    } else {
        format!("test/{rest}")
    }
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

/// `path` spelled as on disk. After a rename that only changes letter case, Git
/// on Windows still reports the old spelling, and the same file must not be
/// selected twice. For a deleted file only the folder is looked up. The path
/// itself when neither exists, so where letter case counts nothing changes.
fn spelled_as_on_disk(root: &Path, path: &str) -> String {
    if is_regular_file_within(root, path) {
        return existing_spelling(root, path);
    }
    let dir = directory_of(path);
    if dir.is_empty() || real_directory(root, dir).is_none() {
        return path.to_string();
    }
    join_dir(&existing_spelling(root, dir), file_name(path))
}

/// `path`, which exists, spelled as in the folder listings.
fn existing_spelling(root: &Path, path: &str) -> String {
    let mut current = root.to_path_buf();
    let mut spelled: Vec<String> = Vec::new();
    for segment in path.split('/') {
        let Ok(entries) = std::fs::read_dir(&current) else {
            return path.to_string();
        };
        let names: Vec<String> = entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        let found = names
            .iter()
            .find(|name| *name == segment)
            .or_else(|| names.iter().find(|name| name.eq_ignore_ascii_case(segment)));
        let Some(name) = found else {
            return path.to_string();
        };
        current.push(name);
        spelled.push(name.clone());
    }
    spelled.join("/")
}

fn refuse(text: String) -> String {
    format!("{text}; {REMEDY}")
}

fn refuse_listed(paths: &BTreeSet<String>, text: &str) -> Result<(), String> {
    if paths.is_empty() {
        Ok(())
    } else {
        Err(refuse(format!("{text}: {}", listed(paths))))
    }
}

pub(super) fn plan_mocha_steps(
    packet: &ImpactPacket,
    repo_root: &Path,
    host: Host,
    cwd: &Path,
    mocha_options: Option<&OsStr>,
) -> Result<Vec<VerificationStep>, String> {
    let root = mocha_project_gate(repo_root, cwd, mocha_options).map_err(refuse)?;
    let mut collected = collect_mocha(packet);
    refuse_listed(
        &collected.unowned,
        "changed path(s) outside what fast scope covers on a Node project",
    )?;
    refuse_listed(
        &collected.manifests,
        "changed package manifest or lockfile(s) that can change which tests run or what they load, which fast scope cannot judge",
    )?;
    let unsafe_paths: Vec<String> = collected
        .code()
        .filter(|path| !is_safe_path(path.as_str()))
        .cloned()
        .collect();
    collected.special.extend(unsafe_paths);
    refuse_listed(
        &collected.special,
        "changed Node path(s) contain characters that node or the command line may treat specially",
    )?;
    collected.respell(&root);
    let nested: BTreeSet<String> = collected
        .code()
        .filter(|path| in_nested_package(&root, directory_of(path.as_str())))
        .cloned()
        .collect();
    refuse_listed(
        &nested,
        "changed Node file(s) in or below a folder that has its own package.json entry (a nested package; a symbolic link or an entry that cannot be inspected counts too), which fast scope does not plan",
    )?;
    refuse_listed(
        &collected.unclear,
        "changed file(s) in a folder named test that are not named like a Mocha test file (<name>.test.js, <name>.spec.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs), so fast scope cannot tell a test from a helper or fixture",
    )?;

    let mut listings: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unreadable: BTreeSet<String> = BTreeSet::new();
    let mut unreadable_mirrors: BTreeSet<String> = BTreeSet::new();
    for source in &collected.sources {
        let dir = directory_of(source.as_str());
        match folder_files(&root, dir) {
            Some(names) => {
                listings.insert(dir.to_string(), names);
            }
            None => {
                unreadable.insert(folder_arg(dir));
            }
        }
        let mirror = mirror_directory(dir);
        if listings.contains_key(&mirror) {
            continue;
        }
        match mirror_files(&root, &mirror) {
            Some(names) => {
                if !in_nested_package(&root, &mirror) {
                    listings.insert(mirror, names);
                }
            }
            None => {
                unreadable_mirrors.insert(folder_arg(&mirror));
            }
        }
    }
    refuse_listed(
        &unreadable,
        "changed Node folder(s) not found or not readable on disk",
    )?;
    refuse_listed(
        &unreadable_mirrors,
        "matching test folder(s) that could not be listed",
    )?;

    let mut selected: BTreeSet<String> = collected
        .tests
        .iter()
        .filter(|path| is_regular_file_within(&root, path.as_str()))
        .cloned()
        .collect();
    let changed_count = selected.len();
    let mut without_tests: BTreeSet<String> = BTreeSet::new();
    for source in &collected.sources {
        let dir = directory_of(source.as_str());
        let candidates = script_stem(file_name(source.as_str()))
            .map(mocha_sibling_names)
            .unwrap_or_default();
        let mut found = false;
        for folder in [dir.to_string(), mirror_directory(dir)] {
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
    refuse_listed(
        &without_tests,
        "no Mocha test file found for changed Node source file(s) (a test file is named <name>.test.js, <name>.spec.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs, in the same folder or in the matching folder under test/)",
    )?;

    let count = selected.len();
    let files = selected
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    if files.len() > MAX_ARG_BYTES {
        return Err(refuse(format!(
            "too many test files to pass on one command line ({count} files, {} bytes of arguments, limit {MAX_ARG_BYTES})",
            files.len()
        )));
    }
    if count == 0 {
        return Err(refuse(
            "no Node source or test file to run among the changed paths".to_string(),
        ));
    }
    if host == Host::Other {
        return Err(refuse(
            "fast scope plans Mocha only on Windows and Linux, the only hosts where it was observed"
                .to_string(),
        ));
    }
    let by_name = count - changed_count;
    let description = if by_name == 0 {
        format!("Scoped: mocha on {count} changed test file(s)")
    } else {
        format!(
            "Scoped: mocha on {count} file(s), {by_name} found by name for changed source file(s)"
        )
    };
    let mut step = VerificationStep {
        command: format!("node {MOCHA_ENTRY} {} {files}", MOCHA_FLAGS.join(" ")),
        timeout_secs: TEST_TIMEOUT_SECS,
        description,
        shell: false,
        budget_source: None,
    };
    crate::verify::runner::stamp_auto_budget(&mut step, None);
    Ok(vec![step])
}
