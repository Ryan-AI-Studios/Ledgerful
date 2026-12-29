//! Which files still import a file that the change deletes or moves (0820), or
//! a name that a changed file no longer offers (0821).
//!
//! Every path and text is read from the side that the change is compared to:
//! the work tree, or the head commit of a range. A reason needs both that the
//! import led to the gone file and that none of the places it can lead to has a
//! file now, so doubt says nothing.
//!
//! An import through an alias of `paths` (0825) is read as the relative import
//! of its targets, from a file of the same name at the top of the repository.

use crate::git::blob::read_blob_at;
use crate::impact::enrichment::ts_paths::{Aliases, Source};
use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider, previous_version};
use crate::impact::packet::{
    ChangedFile, GoneImport, GoneName, ImpactPacket, PreviousContent, primary_changes,
};
use crate::index::import_sites::{Import, ImportSite, import_sites};
use crate::index::module_exports::offered::{offers_names, possible_names, sure_names};
use crate::index::resolve::{
    Family, ImportIndex, file_family, join_path, python_bases, script_paths,
};
use miette::{IntoDiagnostic, Result, miette};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::Path;
use std::time::Instant;

/// Path of a changed file → the names that it offered and no longer does.
type Lost = BTreeMap<String, BTreeSet<String>>;

/// Gone files that are looked at in one run, and changed files that are read for
/// their names.
const MAX_GONE: usize = 200;
/// Files that name a gone file and are parsed in one run.
const MAX_CANDIDATES: usize = 2000;
/// A larger file is not read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

pub struct GoneImportProvider;

impl EnrichmentProvider for GoneImportProvider {
    fn name(&self) -> &'static str {
        "Gone Import Enrichment Provider"
    }

    fn enrich(&self, context: &EnrichmentContext, packet: &mut ImpactPacket) -> Result<()> {
        // Fills the previous text of the changed files once, for every provider.
        if packet.analysis_mode != "prospective" && packet.changes.iter().any(keeps_names) {
            previous_version::load(&context.project_root, packet);
        }
        let (found, names) = find(context, packet)?;
        // What to read: the importers belong to the files that must be touched.
        if let Some(blast) = packet.blast_radius.as_mut() {
            let importers = found.iter().map(|gone| &gone.importer);
            for importer in importers.chain(names.iter().map(|gone| &gone.importer)) {
                blast.must_touch_files.push(importer.clone());
                blast.priority_files.insert(importer.clone());
            }
            blast.must_touch_files.sort_unstable();
            blast.must_touch_files.dedup();
        }
        packet.change_basis.gone_imports = found;
        packet.change_basis.gone_names = names;
        Ok(())
    }
}

/// The side that the change is compared to.
struct Side<'a> {
    root: &'a Path,
    /// `None` for the work tree.
    commit: Option<(&'a gix::Repository, &'a str)>,
    files: BTreeSet<String>,
}

impl Side<'_> {
    fn exists(&self, path: &str) -> bool {
        match self.commit {
            Some(_) => self.files.contains(path),
            None => self.root.join(path).is_file(),
        }
    }

    /// `None` also for a file over the size limit.
    fn read(&self, path: &str) -> Option<String> {
        let bytes = match self.commit {
            Some((repo, commit)) => read_blob_at(repo, Some(commit), Path::new(path))?,
            None => {
                let file = std::fs::File::open(self.root.join(path)).ok()?;
                let mut bytes = Vec::new();
                file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
                bytes
            }
        };
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return None;
        }
        String::from_utf8(bytes).ok()
    }
}

impl Source for Side<'_> {
    fn exists(&self, path: &str) -> bool {
        Side::exists(self, path)
    }

    fn read(&self, path: &str) -> Option<String> {
        Side::read(self, path)
    }
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The families whose files are imported by path.
fn family_of(path: &str) -> Option<Family> {
    file_family(path)
        .filter(|family| matches!(family, Family::Script | Family::Python | Family::Rust))
}

/// A file that stays and whose names can be read.
fn keeps_names(change: &ChangedFile) -> bool {
    matches!(change.status.as_str(), "Modified" | "Renamed") && offers_names(&slashed(&change.path))
}

/// The names that each changed file offered before and cannot offer now.
fn lost_names(context: &EnrichmentContext, packet: &ImpactPacket, side: &Side) -> Lost {
    let mut lost = Lost::new();
    let Some(files) = packet.change_basis.files.as_ref() else {
        return lost;
    };
    let mut changes = primary_changes(&packet.changes);
    changes.retain(|change| keeps_names(change));
    if changes.len() > MAX_GONE {
        context.add_warning(format!(
            "Imports of gone names: only {MAX_GONE} of {} changed files were read.",
            changes.len()
        ));
        changes.truncate(MAX_GONE);
    }
    for change in changes {
        let Some(PreviousContent::Text(before)) =
            files.get(&change.path).map(|basis| &basis.previous)
        else {
            continue;
        };
        let path = slashed(&change.path);
        let old_path = change
            .old_path
            .as_deref()
            .map_or_else(|| path.clone(), slashed);
        if before.len() as u64 > MAX_FILE_BYTES || family_of(&path) != family_of(&old_path) {
            continue;
        }
        let Some(now) = side.read(&path).filter(|now| now != before) else {
            continue;
        };
        let Some(mut names) = sure_names(&old_path, before).filter(|names| !names.is_empty())
        else {
            continue;
        };
        let Some(possible) = possible_names(&path, &now) else {
            continue;
        };
        names.retain(|name| !possible.contains(name));
        if !names.is_empty() {
            lost.insert(path, names);
        }
    }
    lost
}

/// The paths that the change takes away.
fn taken_away(changes: &[ChangedFile]) -> BTreeSet<String> {
    changes
        .iter()
        .filter_map(|change| match change.status.as_str() {
            "Deleted" => Some(slashed(&change.path)),
            "Renamed" => change.old_path.as_deref().map(slashed),
            _ => None,
        })
        .filter(|path| family_of(path).is_some())
        .collect()
}

/// Every file of the side. `args` start a `git` command that lists paths.
fn git_paths(root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let output = crate::git::git_command()?
        .args(args)
        .current_dir(root)
        .output()
        .into_diagnostic()?;
    // `git grep` ends with 1 when nothing matches.
    let nothing = output.status.code() == Some(1) && output.stderr.is_empty();
    if !output.status.success() && !nothing {
        return Err(miette!(
            "git {} failed: {}",
            args.iter().take(3).copied().collect::<Vec<_>>().join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| std::str::from_utf8(path).ok())
        .map(str::to_string)
        .collect())
}

/// What the text of a file that imports `gone` holds. Only a first filter.
fn needles_of(gone: &str, needles: &mut BTreeSet<String>) {
    let (folder, name) = gone.rsplit_once('/').unwrap_or(("", gone));
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let stem = stem.strip_suffix(".d").unwrap_or(stem);
    let folder_name = folder.rsplit('/').next().unwrap_or_default();
    match family_of(gone) {
        // `.`, `..` and `./` name an index file too.
        Some(Family::Script) if stem == "index" => {
            needles.extend(["import", "require", "export"].map(str::to_string));
        }
        Some(Family::Python) if stem == "__init__" && !folder_name.is_empty() => {
            needles.insert(folder_name.to_string());
        }
        Some(Family::Rust) if stem == "mod" && !folder_name.is_empty() => {
            needles.insert(folder_name.to_string());
        }
        _ => {
            needles.insert(stem.to_string());
        }
    }
}

fn pathspecs(family: Family) -> &'static [&'static str] {
    match family {
        Family::Python => &["*.py", "*.pyi"],
        Family::Rust => &["*.rs"],
        _ => &[
            "*.js", "*.jsx", "*.mjs", "*.cjs", "*.ts", "*.tsx", "*.mts", "*.cts",
        ],
    }
}

/// The files of the side whose text can name one of the files in `gone`.
/// `aliased` are further words that a script can name one by.
fn candidates(
    side: &Side,
    gone: &BTreeSet<String>,
    package: bool,
    aliased: BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut wanted: BTreeMap<u8, (Family, BTreeSet<String>)> = BTreeMap::new();
    for path in gone {
        let Some(family) = family_of(path) else {
            continue;
        };
        let key = match family {
            Family::Python => 1,
            Family::Rust => 2,
            _ => 0,
        };
        let entry = wanted
            .entry(key)
            .or_insert_with(|| (family, BTreeSet::new()));
        needles_of(path, &mut entry.1);
        if package && family == Family::Python {
            entry.1.insert("from .".to_string());
        }
    }
    if let Some((_, needles)) = wanted.get_mut(&0) {
        needles.extend(aliased);
    }
    let mut found = BTreeSet::new();
    for (family, needles) in wanted.values() {
        let mut args = vec!["grep", "-z", "-l", "-I", "-F", "--full-name"];
        if side.commit.is_none() {
            args.push("--untracked");
        }
        for needle in needles {
            args.extend(["-e", needle.as_str()]);
        }
        if let Some((_, commit)) = side.commit {
            args.push(commit);
        }
        args.push("--");
        args.extend(pathspecs(*family));
        let prefix = side.commit.map(|(_, commit)| format!("{commit}:"));
        for path in git_paths(side.root, &args)? {
            let path = match &prefix {
                Some(prefix) => path.strip_prefix(prefix.as_str()).unwrap_or(&path),
                None => &path,
            };
            found.insert(path.to_string());
        }
    }
    Ok(found)
}

type Found = (Vec<GoneImport>, Vec<GoneName>);

fn find(context: &EnrichmentContext, packet: &ImpactPacket) -> Result<Found> {
    // Prospective paths have no edit to compare.
    if packet.analysis_mode == "prospective" {
        return Ok(Found::default());
    }
    let mut gone = taken_away(&packet.changes);
    if gone.is_empty() && !packet.changes.iter().any(keeps_names) {
        return Ok(Found::default());
    }

    let root = context.project_root.as_path();
    let repo = crate::git::repo::open_repo(root).into_diagnostic()?;
    let base = packet.change_basis.base_commit.as_deref();
    let head = packet.change_basis.head_commit.as_deref();
    let of_range = head.is_some() || matches!(packet.analysis_mode.as_str(), "base_ref" | "range");
    // A range run without its base cannot tell what was there before.
    if of_range && base.is_none() {
        return Ok(Found::default());
    }
    let commit = of_range.then(|| (&repo, head.unwrap_or("HEAD")));
    let mut side = Side {
        root,
        commit,
        files: BTreeSet::new(),
    };
    let lost = lost_names(context, packet, &side);
    if gone.is_empty() && lost.is_empty() {
        return Ok(Found::default());
    }
    let listed = match commit {
        Some((_, commit)) => git_paths(
            root,
            &["ls-tree", "-r", "-z", "--name-only", "--full-tree", commit],
        )?,
        None => git_paths(
            root,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        )?,
    };
    side.files = listed
        .into_iter()
        .filter(|path| !path.split('/').any(|part| part == "node_modules"))
        .filter(|path| commit.is_some() || root.join(path).is_file())
        .collect();

    // A file that is still there is not gone, and one that never was there is
    // not taken away.
    gone.retain(|path| !side.exists(path) && read_blob_at(&repo, base, Path::new(path)).is_some());
    if gone.len() > MAX_GONE {
        context.add_warning(format!(
            "Imports of gone files: only {MAX_GONE} of {} gone files were looked for.",
            gone.len()
        ));
        gone = gone.into_iter().take(MAX_GONE).collect();
    }

    // A file that Git ignores now is made by a build, so its importers are right.
    if !gone.is_empty() {
        let mut args = vec![
            "-c",
            "core.quotePath=false",
            "check-ignore",
            "--no-index",
            "--",
        ];
        args.extend(gone.iter().map(String::as_str));
        // `-z` needs its paths on stdin, so this list has one path on each line.
        for built in git_paths(root, &args)?.iter().flat_map(|list| list.lines()) {
            gone.remove(built);
        }
    }
    if gone.is_empty() && lost.is_empty() {
        return Ok(Found::default());
    }

    let changed: HashSet<String> = packet
        .changes
        .iter()
        .flat_map(|change| std::iter::once(change.path.as_path()).chain(change.old_path.as_deref()))
        .map(slashed)
        .collect();
    let named: BTreeSet<String> = gone.iter().chain(lost.keys()).cloned().collect();
    // `from . import x` does not name the folder of its package.
    let package = lost
        .keys()
        .any(|path| path == "__init__.py" || path.ends_with("/__init__.py"));
    let aliases = Aliases::new(&side, &changed);
    let aliased = aliases.needles(&side.files, &named);
    let mut importers: Vec<(bool, String)> = candidates(&side, &named, package, aliased)?
        .into_iter()
        .filter(|path| side.files.contains(path))
        .map(|path| (changed.contains(&path), path))
        .collect();
    if importers.is_empty() {
        return Ok(Found::default());
    }
    // Files outside the change first.
    importers.sort();
    if importers.len() > MAX_CANDIDATES {
        context.add_warning(format!(
            "Imports of gone files: only {MAX_CANDIDATES} of {} files that may import one were read.",
            importers.len()
        ));
        importers.truncate(MAX_CANDIDATES);
    }

    let manifest_changed = changed.iter().any(|path| is_python_manifest(path));
    let check = Check::new(&side, &gone, manifest_changed, &aliases);
    let mut found = BTreeMap::new();
    let mut found_names = BTreeMap::new();
    let mut unread = 0;
    for (in_change, importer) in &importers {
        if context
            .overall_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            context.add_warning(
                "Imports of gone files: stopped at the time limit; not all files were read."
                    .to_string(),
            );
            break;
        }
        let Some(text) = side.read(importer) else {
            unread += 1;
            continue;
        };
        for site in import_sites(importer, &text) {
            let guarded = site.guarded;
            // One certain place outweighs a guarded one.
            if let Some(written) = check.broken(importer, &site.import) {
                found
                    .entry((importer.clone(), written))
                    .and_modify(|entry: &mut (bool, bool)| entry.0 &= guarded)
                    .or_insert((guarded, *in_change));
            }
            for (written, name) in check.nameless(importer, &site, &lost) {
                found_names
                    .entry((importer.clone(), written, name))
                    .and_modify(|entry: &mut (bool, bool)| entry.0 &= guarded)
                    .or_insert((guarded, *in_change));
            }
        }
    }
    if unread > 0 {
        context.add_warning(format!(
            "Imports of gone files: {unread} files were too large or not readable."
        ));
    }

    let mut found: Vec<GoneImport> = found
        .into_iter()
        .map(|((importer, written), (optional, in_change))| GoneImport {
            importer,
            written,
            optional,
            in_change,
        })
        .collect();
    found.sort_by(|a, b| {
        (a.optional, a.in_change, &a.importer, &a.written).cmp(&(
            b.optional,
            b.in_change,
            &b.importer,
            &b.written,
        ))
    });
    let mut names: Vec<GoneName> = found_names
        .into_iter()
        .map(
            |((importer, written, name), (optional, in_change))| GoneName {
                importer,
                name,
                written,
                optional,
                in_change,
            },
        )
        .collect();
    // Stable: the order of the keys stays within each group.
    names.sort_by_key(|gone| (gone.optional, gone.in_change));
    Ok((found, names))
}

/// The imports of the side, read with the gone files and without them.
struct Check<'a> {
    side: &'a Side<'a>,
    gone: HashSet<i64>,
    gone_paths: &'a BTreeSet<String>,
    ids: BTreeMap<String, i64>,
    before: ImportIndex,
    now: ImportIndex,
    /// A Python manifest is part of the change.
    manifest_changed: bool,
    aliases: &'a Aliases<'a>,
}

impl<'a> Check<'a> {
    fn new(
        side: &'a Side<'a>,
        gone_paths: &'a BTreeSet<String>,
        manifest_changed: bool,
        aliases: &'a Aliases<'a>,
    ) -> Self {
        let ids: BTreeMap<String, i64> = side
            .files
            .iter()
            .chain(gone_paths)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .zip(1..)
            .map(|(path, id)| (path.clone(), id))
            .collect();
        let read = |path: &str| side.read(path);
        let before =
            ImportIndex::with_manifests(ids.iter().map(|(path, id)| (*id, path.as_str())), read);
        let now = ImportIndex::with_manifests(
            ids.iter()
                .filter(|(path, _)| side.files.contains(*path))
                .map(|(path, id)| (*id, path.as_str())),
            read,
        );
        let gone = gone_paths
            .iter()
            .filter_map(|path| ids.get(path).copied())
            .collect();
        Self {
            side,
            gone,
            gone_paths,
            ids,
            before,
            now,
            manifest_changed,
            aliases,
        }
    }

    /// The modules that `module` of a script stands for, and the file that they
    /// count from: itself, or the targets of an alias from the top of the
    /// repository.
    fn script_modules<'i>(&self, importer: &'i str, module: &str) -> (&'i str, Vec<String>) {
        match self.aliases.targets(importer, module) {
            Some(targets) => (
                importer.rsplit_once('/').map_or(importer, |(_, name)| name),
                targets,
            ),
            None => (importer, vec![module.to_string()]),
        }
    }

    /// How the import is written, when it led to a gone file and leads to no
    /// file now.
    fn broken(&self, importer: &str, import: &Import) -> Option<String> {
        let id = *self.ids.get(importer)?;
        match import {
            Import::Script(module) => {
                let (from, modules) = self.script_modules(importer, module);
                // The first file that was there is the one that was meant.
                let first = modules.iter().find_map(|module| {
                    script_paths(from, module)
                        .into_iter()
                        .find(|path| self.ids.contains_key(path))
                })?;
                let leads = modules
                    .iter()
                    .any(|module| self.script_leads_on(from, module));
                (self.gone_paths.contains(&first) && !leads).then(|| module.clone())
            }
            Import::Python(module) => self
                .python_broken(importer, id, module)
                .map(|_| module.clone()),
            Import::PythonName { module, name } => {
                let written = if module.ends_with('.') {
                    format!("{module}{name}")
                } else {
                    format!("{module}.{name}")
                };
                let gone = self.python_broken(importer, id, &written)?;
                (!self.package_gives(gone, name)).then_some(written)
            }
            Import::RustMod(name) => {
                let files = self.before.module_files(id, name, false);
                let led = !files.is_empty() && files.iter().all(|f| self.gone.contains(f));
                let leads = self
                    .before
                    .module_paths(id, name, false)
                    .iter()
                    .any(|path| self.side.exists(path));
                (led && !leads).then(|| format!("mod {name}"))
            }
            Import::RustPath { name, relative } => {
                let folder = importer.rsplit_once('/').map_or("", |(folder, _)| folder);
                let target = join_path(folder, relative)?;
                (self.gone_paths.contains(&target) && !self.side.exists(&target))
                    .then(|| format!("mod {name}"))
            }
        }
    }

    /// The names that `site` takes from a changed file that no longer has them,
    /// each with the module as written.
    fn nameless(&self, importer: &str, site: &ImportSite, lost: &Lost) -> Vec<(String, String)> {
        if lost.is_empty() {
            return Vec::new();
        }
        match &site.import {
            Import::Script(module) if !site.names.is_empty() => {
                let names = self
                    .only_script(importer, module)
                    .and_then(|path| lost.get(&path));
                let Some(names) = names else {
                    return Vec::new();
                };
                site.names
                    .iter()
                    .filter(|name| names.contains(*name))
                    .map(|name| (module.clone(), name.clone()))
                    .collect()
            }
            Import::PythonName { module, name } => {
                let broken = self.only_python(importer, module).is_some_and(|path| {
                    lost.get(path).is_some_and(|names| names.contains(name))
                        && !self.submodule(path, name)
                });
                if broken {
                    vec![(module.clone(), name.clone())]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// The one file that a relative or aliased script import can mean.
    fn only_script(&self, importer: &str, module: &str) -> Option<String> {
        let (from, modules) = self.script_modules(importer, module);
        let mut paths: Vec<String> = modules
            .iter()
            .flat_map(|module| script_paths(from, module))
            .collect();
        paths.retain(|path| self.side.exists(path));
        paths.sort();
        paths.dedup();
        let elsewhere = modules
            .iter()
            .any(|module| self.script_answers_elsewhere(from, module));
        if paths.len() != 1 || elsewhere {
            return None;
        }
        paths.pop()
    }

    /// The one file that the Python module `module` can mean.
    fn only_python(&self, importer: &str, module: &str) -> Option<&str> {
        let id = *self.ids.get(importer)?;
        let relative = module.starts_with('.');
        let files = self.now.python_files(id, module);
        let first = if relative {
            *files.first()?
        } else {
            self.now.python_module(id, module)?
        };
        if files.len() > 1 || files.first().is_some_and(|file| *file != first) {
            return None;
        }
        // Another one in a source folder.
        if !relative && !files.is_empty() && !self.now.python_roots(module).is_empty() {
            return None;
        }
        self.ids
            .iter()
            .find(|(_, id)| **id == first)
            .map(|(path, _)| path.as_str())
    }

    /// Whether `name` can be a module of the package `path`, which an import of
    /// the name loads by itself.
    fn submodule(&self, path: &str, name: &str) -> bool {
        let Some(package) = path.strip_suffix("__init__.py") else {
            return false;
        };
        if !package.is_empty() && !package.ends_with('/') {
            return false;
        }
        let base = format!("{package}{name}");
        let below = format!("{base}/");
        [".py", ".pyi", ".pyx", ".so", ".pyd", ".pyc"]
            .iter()
            .any(|end| self.side.exists(&format!("{base}{end}")))
            || self
                .side
                .files
                .range(below.clone()..)
                .next()
                .is_some_and(|file| file.starts_with(&below))
            // A compiled module has more in its name: `x.cpython-312.so`.
            || self
                .side
                .files
                .range(format!("{base}.")..)
                .next()
                .is_some_and(|file| file.starts_with(&format!("{base}.")))
    }

    /// Whether any file of the side can answer to a relative script import.
    fn script_leads_on(&self, importer: &str, module: &str) -> bool {
        script_paths(importer, module)
            .iter()
            .any(|path| self.side.exists(path))
            || self.script_answers_elsewhere(importer, module)
    }

    /// Whether a file beside the usual ones can answer to it.
    fn script_answers_elsewhere(&self, importer: &str, module: &str) -> bool {
        let Some(base) = join_path(
            importer.rsplit_once('/').map_or("", |(folder, _)| folder),
            module,
        ) else {
            return true;
        };
        let stem = base
            .rsplit_once('.')
            .map_or(base.as_str(), |(stem, _)| stem);
        // What TypeScript, Node and bundlers also take for the same words.
        let mut others: Vec<String> = [
            "json",
            "node",
            "ios.js",
            "ios.ts",
            "ios.tsx",
            "android.js",
            "android.ts",
            "android.tsx",
            "native.js",
            "native.ts",
            "native.tsx",
            "web.js",
            "web.ts",
            "web.tsx",
        ]
        .iter()
        .map(|extension| format!("{base}.{extension}"))
        .collect();
        others.extend(
            ["package.json", "index.json", "index.node"].map(|file| join_below(&base, file)),
        );
        // A declaration stands for a file made elsewhere. JavaScript loads none.
        if [".ts", ".tsx", ".mts", ".cts"]
            .iter()
            .any(|end| importer.ends_with(end))
        {
            others.extend(["d.ts", "d.mts", "d.cts"].map(|end| format!("{base}.{end}")));
            others.extend(["d.ts", "d.mts", "d.cts"].map(|end| format!("{stem}.{end}")));
            others.push(join_below(&base, "index.d.ts"));
        }
        others.iter().any(|path| self.side.exists(path))
    }

    /// The gone file that `module` led to, when nothing answers to it now.
    fn python_broken(&self, importer: &str, id: i64, module: &str) -> Option<&str> {
        let relative = module.starts_with('.');
        let first = if relative {
            self.before.python_files(id, module).first().copied()
        } else {
            self.before.python_module(id, module)
        }?;
        if !self.gone.contains(&first) {
            return None;
        }
        // Another file, also in another source folder.
        if !self.now.python_files(id, module).is_empty()
            || (!relative
                && (self.now.python_module(id, module).is_some()
                    || !self.now.python_roots(module).is_empty()))
        {
            return None;
        }
        let gone_path = self
            .ids
            .iter()
            .find(|(_, id)| **id == first)
            .map(|(path, _)| path.as_str())?;
        if !relative && self.python_dependency(gone_path, module) {
            return None;
        }
        // The folder of a package is one without `__init__.py` too.
        let was_package = gone_path.ends_with("/__init__.py");
        // Where the importer looks, and where the gone file was: `src/shop`.
        let mut bases = python_bases(importer, module);
        bases.push(python_stem(gone_path).to_string());
        for base in bases {
            let compiled = [".py", ".pyi", ".pyx", ".so", ".pyd", ".pyc"]
                .iter()
                .any(|end| self.side.exists(&format!("{base}{end}")));
            // A folder of modules imports as a package without `__init__.py`.
            let below = format!("{base}/");
            let folder =
                self.has_modules(&below) || (was_package && self.below(&below).next().is_some());
            if compiled || folder || self.side.exists(&join_below(&base, "__init__.py")) {
                return None;
            }
        }
        Some(gone_path)
    }

    /// Whether a package from outside can answer to `module` now: nothing of its
    /// first part is left here, and a manifest names a package like it or is
    /// part of the change. `PyYAML` gives `yaml`, and `Pillow` gives `PIL`.
    fn python_dependency(&self, gone: &str, module: &str) -> bool {
        let top = module.split('.').next().unwrap_or(module);
        // `src/shop` of `src/shop/a.py` and `shop.a`.
        let root = python_stem(gone)
            .strip_suffix(&module.replace('.', "/"))
            .unwrap_or_default();
        let base = format!("{root}{top}");
        if self.side.exists(&format!("{base}.py")) || self.has_modules(&format!("{base}/")) {
            return false;
        }
        let top = top.to_lowercase();
        self.manifest_changed
            || self
                .side
                .files
                .iter()
                .filter(|path| is_python_manifest(path))
                .any(|path| {
                    self.side.read(path).is_none_or(|text| {
                        text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-'))
                            .map(|word| word.replace('-', "_").to_lowercase())
                            .any(|word| word == top || (top.len() > 2 && word.contains(&top)))
                    })
                })
    }

    /// Whether a Python file is below `folder`, which ends with `/`.
    fn has_modules(&self, folder: &str) -> bool {
        self.below(folder).any(|path| path.ends_with(".py"))
    }

    fn below<'p>(&'p self, folder: &'p str) -> impl Iterator<Item = &'p String> {
        self.side
            .files
            .range(folder.to_string()..)
            .take_while(move |path| path.starts_with(folder))
    }

    /// Whether the package of the gone module can give `name` by itself.
    fn package_gives(&self, gone: &str, name: &str) -> bool {
        // `pkg` of `pkg/a.py` and of `pkg/a/__init__.py`.
        let module = gone.strip_suffix("/__init__.py").unwrap_or(gone);
        let package = module.rsplit_once('/').map_or("", |(folder, _)| folder);
        ["__init__.py", "__init__.pyi"].iter().any(|file| {
            let path = join_below(package, file);
            self.side.exists(&path)
                && self.side.read(&path).is_none_or(|text| {
                    text.contains("import *")
                        || text.contains("__getattr__")
                        || text
                            .split(|c: char| !c.is_alphanumeric() && c != '_')
                            .any(|word| word == name)
                })
        })
    }
}

/// `src/shop` of `src/shop.py` and of `src/shop/__init__.py`.
fn python_stem(path: &str) -> &str {
    let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    stem.strip_suffix("/__init__").unwrap_or(stem)
}

/// A file that declares Python packages from outside.
fn is_python_manifest(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    matches!(
        file,
        "pyproject.toml" | "setup.py" | "setup.cfg" | "Pipfile"
    ) || (file.contains("requirements") && file.ends_with(".txt"))
}

fn join_below(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"{"compilerOptions":{"paths":{"@/*":["./src/*","./lib/*"]}}}"#;

    /// What an import of `module` in `src/b.ts` gives when `gone` were taken
    /// away: whether it is broken, and the file that it can mean.
    fn read(files: &[&str], gone: &[&str], module: &str) -> (Option<String>, Option<String>) {
        let root = tempfile::tempdir().expect("folder");
        for path in files.iter().chain(&["tsconfig.json", "src/b.ts"]) {
            let file = root.path().join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("folders");
            std::fs::write(file, CONFIG).expect("file");
        }
        let side = Side {
            root: root.path(),
            commit: None,
            files: files
                .iter()
                .chain(&["tsconfig.json", "src/b.ts"])
                .map(|path| (*path).to_string())
                .collect(),
        };
        let gone: BTreeSet<String> = gone.iter().map(|path| (*path).to_string()).collect();
        let changed = HashSet::new();
        let aliases = Aliases::new(&side, &changed);
        let check = Check::new(&side, &gone, false, &aliases);
        (
            check.broken("src/b.ts", &Import::Script(module.to_string())),
            check.only_script("src/b.ts", module),
        )
    }

    #[test]
    fn an_alias_is_read_as_a_relative_import_of_its_targets() {
        let broken = Some("@/a".to_string());
        assert_eq!(read(&[], &["src/a.ts"], "@/a"), (broken.clone(), None));
        assert_eq!(read(&[], &["lib/a.ts"], "@/a").0, broken);
        // Another target, or a file beside the usual ones, still answers.
        assert_eq!(read(&["lib/a.ts"], &["src/a.ts"], "@/a").0, None);
        assert_eq!(read(&["src/a.d.ts"], &["src/a.ts"], "@/a").0, None);
        assert_eq!(read(&["src/a/index.ts"], &["src/a.ts"], "@/a").0, None);
        // No target had a gone file, and a package is not looked for.
        assert_eq!(read(&[], &["other/a.ts"], "@/a").0, None);
        assert_eq!(read(&[], &["src/a.ts"], "a").0, None);
        assert_eq!(read(&[], &["src/a.ts"], "./a").0, Some("./a".to_string()));
    }

    #[test]
    fn a_name_is_looked_for_in_the_one_file_of_all_targets() {
        let one = Some("lib/a.ts".to_string());
        assert_eq!(read(&["lib/a.ts"], &[], "@/a").1, one);
        assert_eq!(read(&["src/a.ts", "lib/a.ts"], &[], "@/a").1, None);
        assert_eq!(read(&["lib/a.ts", "src/a.json"], &[], "@/a").1, None);
    }
}
