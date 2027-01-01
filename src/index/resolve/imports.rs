//! A plain call follows its import (0760).
//!
//! Rust `use`, a relative TypeScript or JavaScript `import { name }` and a
//! Python `from module import name` say which function a plain call means.
//! When the index cannot tell, [`resolve_import`] gives no answer and the
//! lookup by name stays.

use super::go::GoProject;
use super::{Family, ResolveCandidate, ResolveInput, ResolveResult};
use super::{ambiguous, inline, is_default_export, resolved, unresolved};
use crate::index::bindings::{BindingInfo, is_use};
use crate::index::call_facts::{ALSO_FROM, ASSIGNED, FILE_READ, OPEN_NAMES};
use crate::index::call_graph::ResolutionStatus;
use crate::index::languages::go::facts::GoDecl;
use crate::index::languages::java::facts::JavaType;
use crate::index::module_exports::GIVEN_ITSELF;
use crate::index::module_path::expand_rooted_callee;
use crate::index::python_builtins::is_python_stdlib;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

/// file_id → bound name → binding.
pub type FileBindings = HashMap<i64, HashMap<String, BindingInfo>>;

/// How many `use` declarations of other files are followed behind one import.
const MAX_RE_EXPORTS: usize = 4;

/// Extensions that a relative script import may leave out, first come first served:
/// a source before the file built from it.
const SCRIPT_EXTENSIONS: [&str; 8] = ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];

/// The modules of Node, which are written with or without `node:`.
const NODE_MODULES: [&str; 51] = [
    "assert",
    "assert/strict",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "dns/promises",
    "domain",
    "events",
    "fs",
    "fs/promises",
    "http",
    "http2",
    "https",
    "inspector",
    "inspector/promises",
    "module",
    "net",
    "os",
    "path",
    "path/posix",
    "path/win32",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "readline/promises",
    "repl",
    "stream",
    "stream/consumers",
    "stream/promises",
    "stream/web",
    "string_decoder",
    "timers",
    "timers/promises",
    "tls",
    "tty",
    "url",
    "util",
    "util/types",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
];

/// Where each indexed file stands, for imports.
#[derive(Debug, Clone, Default)]
pub struct ImportIndex {
    /// The Go modules and packages (0863).
    go: GoProject,
    /// What the Go declarations say by symbol id (0877), from
    /// [`ImportIndex::read_go`].
    pub(super) go_facts: HashMap<i64, GoDecl>,
    /// The Java types by symbol id (0870), from [`ImportIndex::read_java`].
    pub(super) java: HashMap<i64, JavaType>,
    paths: HashMap<i64, String>,
    ids: HashMap<String, i64>,
    rust: HashMap<i64, Location>,
    /// (crate, module) → files of that module.
    modules: HashMap<(String, String), Vec<i64>>,
    /// file_id → folder of its Cargo package.
    package_of: HashMap<i64, String>,
    packages: HashMap<String, Package>,
    /// Folder of a JavaScript project → whether it has a `package.json`; the others
    /// have a `tsconfig.json` or `jsconfig.json`.
    script_projects: HashMap<String, bool>,
    /// The names of the `package.json` files above the scripts.
    script_packages: HashSet<String>,
    /// The folders and the file names, without extension, of the scripts.
    script_names: HashSet<String>,
    /// Each end of the module path of a Python file → the files.
    python_modules: HashMap<String, Vec<i64>>,
    /// The last name of a script without its extension, and for an `index`
    /// file the name of its folder → the files.
    script_ends: HashMap<String, Vec<i64>>,
}

/// What [`ResolveInput`] needs to follow an import.
#[derive(Debug, Clone, Copy)]
pub struct Imports<'a> {
    pub index: &'a ImportIndex,
    pub bindings: &'a FileBindings,
}

/// The place of a Rust file: the crate it is compiled into and its module.
#[derive(Debug, Clone)]
struct Location {
    /// The folder of the crate root, or the file itself when it is one alone.
    krate: String,
    module: String,
    /// A crate root, whose own module is `crate` whatever `module` says.
    root: bool,
}

#[derive(Debug, Clone)]
struct Package {
    lib_name: String,
    lib_dir: String,
    /// The name in code → the folder of a dependency of this repository, or
    /// `None` for a crate from outside.
    dependencies: HashMap<String, Option<String>>,
}

/// What a `use` path leads to.
enum UsePath {
    Unknown,
    /// Proven to be another crate.
    External,
    /// `name` in one of these (crate, module) readings.
    Local {
        name: String,
        modules: Vec<(String, String)>,
    },
}

/// What a Rust path written in a file names.
pub(crate) enum PathTarget {
    Unknown,
    /// Another crate.
    External,
    /// `name` in one of these files.
    Files {
        name: String,
        files: Vec<i64>,
    },
}

#[derive(Default)]
struct Found<'a> {
    functions: Vec<&'a ResolveCandidate>,
    external: bool,
}

/// What the resolver takes from the `Cargo.toml`, `package.json`,
/// `tsconfig.json` and `jsconfig.json` files.
struct Manifests {
    /// See [`ImportIndex::script_projects`].
    script_projects: HashMap<String, bool>,
    script_packages: HashSet<String>,
    packages: HashMap<String, Package>,
}

impl Manifests {
    /// `paths` are the indexed files, written with `/`.
    fn read<'a>(
        paths: impl Iterator<Item = &'a str> + Clone,
        read: &impl Fn(&str) -> Option<String>,
    ) -> Self {
        let script_folders = folders_above(paths.clone(), Family::Script);
        let script_packages = script_folders
            .iter()
            .filter_map(|folder| {
                let text = read(&in_folder(folder, "package.json"))?;
                let value: serde_json::Value = serde_json::from_str(&text).ok()?;
                value.get("name")?.as_str().map(str::to_string)
            })
            .collect();
        let script_projects = script_folders
            .into_iter()
            .filter_map(|folder| {
                let has = |name: &str| read(&in_folder(&folder, name)).is_some();
                let package = has("package.json");
                (package || has("tsconfig.json") || has("jsconfig.json"))
                    .then_some((folder, package))
            })
            .collect();
        let manifests: HashMap<String, toml::Table> = folders_above(paths, Family::Rust)
            .into_iter()
            .filter_map(|folder| {
                let table = read(&in_folder(&folder, "Cargo.toml"))?
                    .parse::<toml::Table>()
                    .ok()?;
                Some((folder, table))
            })
            .collect();
        Self {
            script_projects,
            script_packages,
            packages: packages(&manifests),
        }
    }
}

/// Every folder above the files of `family`, the top one as `""`.
fn folders_above<'a>(paths: impl Iterator<Item = &'a str>, family: Family) -> HashSet<String> {
    let mut folders: HashSet<String> = HashSet::new();
    for path in paths.filter(|path| super::file_family(path) == Some(family)) {
        let mut folder = parent(path);
        while folders.insert(folder.to_string()) && !folder.is_empty() {
            folder = parent(folder);
        }
    }
    folders
}

/// A digest of what the resolver takes from the manifests of the indexed
/// `files` (0872). Of the facts, not of the files: a new version number
/// changes no link.
pub(crate) fn manifest_digest(
    files: &[String],
    read: impl Fn(&str) -> Option<String>,
) -> serde_json::Result<String> {
    let paths: Vec<String> = files.iter().map(|path| path.replace('\\', "/")).collect();
    let found = Manifests::read(paths.iter().map(String::as_str), &read);
    // In one order, or an unchanged project gives another digest.
    let projects: BTreeMap<&String, &bool> = found.script_projects.iter().collect();
    let names: BTreeSet<&String> = found.script_packages.iter().collect();
    let packages: BTreeMap<&String, _> = found
        .packages
        .iter()
        .map(|(folder, package)| {
            let dependencies: BTreeMap<&String, &Option<String>> =
                package.dependencies.iter().collect();
            (folder, (&package.lib_name, &package.lib_dir, dependencies))
        })
        .collect();
    let bytes = serde_json::to_vec(&(projects, names, packages))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

impl ImportIndex {
    /// `files` are all indexed files. The `Cargo.toml` files above the Rust
    /// ones, the project files above the scripts, the `go.mod` files above the
    /// Go ones and the `package` line of each Go folder are read from
    /// `repo_root`.
    pub fn new<'a>(repo_root: &Path, files: impl IntoIterator<Item = (i64, &'a str)>) -> Self {
        Self::with_manifests(files, |path| {
            std::fs::read_to_string(repo_root.join(path)).ok()
        })
    }

    /// [`Self::new`] with a reader of files by their path in the repository.
    pub(crate) fn with_manifests<'a>(
        files: impl IntoIterator<Item = (i64, &'a str)>,
        read: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut index = Self::default();
        for (id, path) in files {
            let path = path.replace('\\', "/");
            index.ids.insert(path.clone(), id);
            index.paths.insert(id, path);
        }

        let found = Manifests::read(index.paths.values().map(String::as_str), &read);
        let go_files = index
            .paths
            .iter()
            .filter(|(_, path)| super::file_family(path) == Some(Family::Go));
        index.go = GoProject::new(
            go_files.map(|(id, path)| (*id, path.as_str())),
            folders_above(index.paths.values().map(String::as_str), Family::Go),
            &read,
        );
        index.script_projects = found.script_projects;
        index.script_packages = found.script_packages;
        index.packages = found.packages;
        index.read_names();

        for (id, path) in &index.paths {
            if !path.ends_with(".rs") {
                continue;
            }
            let mut folder = parent(path);
            let package = loop {
                if index.packages.contains_key(folder) {
                    break Some(folder);
                }
                if folder.is_empty() {
                    break None;
                }
                folder = parent(folder);
            };
            if let Some(package) = package {
                index.package_of.insert(*id, package.to_string());
            }
            if let Some(location) = locate(path, package, &index.ids) {
                index
                    .modules
                    .entry((location.krate.clone(), location.module.clone()))
                    .or_default()
                    .push(*id);
                index.rust.insert(*id, location);
            }
        }
        for files in index.modules.values_mut() {
            files.sort_unstable();
        }
        index
    }

    pub(super) fn go(&self) -> &GoProject {
        &self.go
    }

    pub(super) fn path_of(&self, file_id: i64) -> Option<&str> {
        self.paths.get(&file_id).map(String::as_str)
    }

    /// Fill the names that an import of another source folder can use.
    fn read_names(&mut self) {
        for (id, path) in &self.paths {
            let Some((stem, extension)) = path.rsplit_once('.') else {
                continue;
            };
            if super::file_family(path) == Some(Family::Script) {
                self.script_names
                    .extend(stem.split('/').map(str::to_string));
                for module in [Some(stem), stem.strip_suffix("/index")]
                    .into_iter()
                    .flatten()
                {
                    let last = module.rsplit('/').next().unwrap_or(module);
                    self.script_ends
                        .entry(last.to_string())
                        .or_default()
                        .push(*id);
                }
            } else if matches!(extension, "py" | "pyi") {
                let module = stem.strip_suffix("/__init__").unwrap_or(stem);
                let module = module.replace('/', ".");
                let mut end = module.as_str();
                loop {
                    self.python_modules
                        .entry(end.to_string())
                        .or_default()
                        .push(*id);
                    let Some((_, rest)) = end.split_once('.') else {
                        break;
                    };
                    end = rest;
                }
            }
        }
    }

    /// Whether a specifier that leads to no function by its path can still be
    /// of the project: an alias, or a package with the name of a `package.json`,
    /// a folder or a script of it.
    fn may_be_of_the_project(&self, module: &str) -> bool {
        let alias = ["@/", "~", "#", "$", "/"]
            .iter()
            .any(|start| module.starts_with(start))
            || (module.starts_with('@') && !module.contains('/'));
        let mut parts = module.splitn(3, '/');
        let (Some(first), second) = (parts.next(), parts.next()) else {
            return alias;
        };
        let (package, name) = match second {
            Some(second) if first.starts_with('@') => (format!("{first}/{second}"), second),
            _ => (first.to_string(), first),
        };
        alias || self.script_packages.contains(&package) || self.script_names.contains(name)
    }

    /// The folders that `@/` can belong to, the nearest first: the one that the
    /// caller's `src` is in, and those with a project file, up to the package.
    fn projects_of<'p>(&self, caller: &'p str) -> Vec<&'p str> {
        let mut home = source_folder(caller).map(parent);
        let mut projects = Vec::new();
        let mut folder = parent(caller);
        loop {
            let package = self.script_projects.get(folder);
            let is_home = home == Some(folder);
            if package.is_some() || is_home {
                projects.push(folder);
            }
            if is_home {
                home = None;
            }
            // `src/esm/package.json` can only tell the kind of the modules.
            if folder.is_empty() || (home.is_none() && package == Some(&true)) {
                break;
            }
            folder = parent(folder);
        }
        if projects.is_empty() {
            projects.push("");
        }
        projects
    }

    /// Of the functions behind `@/` and the like, keep those of the caller's own
    /// project. `src` goes first, then the project's folder, then any other folder
    /// in it. All stay when none is there.
    fn keep_own_root<T>(&self, caller: &str, found: &mut Vec<(T, bool, &str)>) {
        for project in self.projects_of(caller) {
            let src = in_folder(project, "src");
            let has = |root: &str| found.iter().any(|f| f.2 == root);
            // `web/app` when both `web/app/ui` and `web/ui` exist: either can be meant.
            let unsure =
                |root: &str| root != project && holds(project, root) && holds(root, caller);
            if has(&src) {
                found.retain(|f| f.2 == src);
                return;
            }
            if has(project) && (holds(&src, caller) || !found.iter().any(|f| unsure(f.2))) {
                found.retain(|f| f.2 == project);
                return;
            }
            if found.iter().any(|f| holds(project, f.2)) {
                found.retain(|f| f.2 == project || holds(project, f.2));
                return;
            }
        }
    }

    /// The module of a Rust file as its own paths read it.
    pub(crate) fn own_module(&self, file_id: i64) -> Option<&str> {
        let at = self.rust.get(&file_id)?;
        Some(if at.root { "crate" } else { &at.module })
    }

    /// Where the path of a `use`, or of a call written like one, leads.
    pub(crate) fn rust_path(
        &self,
        file_id: i64,
        path: &str,
        bindings: &FileBindings,
    ) -> PathTarget {
        match self.read_use(file_id, path, bindings) {
            UsePath::Unknown => PathTarget::Unknown,
            UsePath::External => PathTarget::External,
            UsePath::Local { name, modules } => PathTarget::Files {
                name,
                files: modules
                    .iter()
                    .filter_map(|module| self.modules.get(module))
                    .flatten()
                    .copied()
                    .collect(),
            },
        }
    }

    /// The indexed files that a relative script import of `module` can mean. The
    /// first is the one meant when all of them exist.
    pub(crate) fn script_files(&self, file_id: i64, module: &str) -> Vec<i64> {
        let Some(caller) = self.paths.get(&file_id) else {
            return Vec::new();
        };
        script_paths(caller, module)
            .iter()
            .filter_map(|path| self.ids.get(path).copied())
            .collect()
    }

    /// The one file that a script can mean by `module` (0814): none when two
    /// exist, such as `x.js` and `x/index.js`.
    pub(super) fn only_script_file(&self, file_id: i64, module: &str) -> Option<i64> {
        if !module.starts_with('.') {
            return self.script_module(file_id, module);
        }
        match self.script_files(file_id, module).as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// Whether a relative script import leads to the `index` file at the top of
    /// the repository.
    fn is_top_entry(&self, file_id: i64, module: &str) -> bool {
        self.script_files(file_id, module)
            .first()
            .and_then(|id| self.paths.get(id))
            .is_some_and(|path| {
                parent(path).is_empty()
                    && Path::new(path.as_str())
                        .file_stem()
                        .is_some_and(|stem| stem == "index")
            })
    }

    /// The files of the Python module `module`, as written in `file_id`.
    pub(crate) fn python_files(&self, file_id: i64, module: &str) -> Vec<i64> {
        let Some(caller) = self.paths.get(&file_id) else {
            return Vec::new();
        };
        let package_itself = module.trim_start_matches('.').is_empty();
        let mut files = Vec::new();
        for path in python_bases(caller, module) {
            // Python takes the package over a module of the same name.
            let package = in_folder(&path, "__init__.py");
            let paths = if package_itself || self.ids.contains_key(&package) {
                vec![package]
            } else {
                vec![format!("{path}.py"), format!("{path}.pyi")]
            };
            files.extend(paths.iter().filter_map(|p| self.ids.get(p).copied()));
        }
        files
    }

    /// The source folders that hold the absolute Python module `module` (0803).
    /// A module of one name counts only in `src`, as it is often a package from
    /// outside.
    pub(crate) fn python_roots(&self, module: &str) -> BTreeSet<&str> {
        let relative = module.replace('.', "/");
        let is_package = |folder: &str| self.ids.contains_key(&in_folder(folder, "__init__.py"));
        let mut roots = BTreeSet::new();
        for id in self.python_modules.get(module).into_iter().flatten() {
            let Some((stem, _)) = self.paths.get(id).and_then(|path| path.rsplit_once('.')) else {
                continue;
            };
            let stem = stem.strip_suffix("/__init__").unwrap_or(stem);
            let Some(root) = stem
                .strip_suffix(relative.as_str())
                .and_then(|root| root.strip_suffix('/'))
            else {
                continue;
            };
            let source = root == "src" || root.ends_with("/src");
            if !is_package(root) && (module.contains('.') || source) {
                roots.insert(root);
            }
        }
        roots
    }

    /// Whether the Python module `module` surely is none of the project (0906):
    /// of the standard library, or with a name and first name that no file has.
    pub(crate) fn python_outside(&self, module: &str) -> bool {
        if module.starts_with('.') {
            return false;
        }
        let top = module.split('.').next().unwrap_or(module);
        is_python_stdlib(top)
            || !(self.python_modules.contains_key(module) || self.python_modules.contains_key(top))
    }

    /// The one file that the Python module `module`, as written in `file_id`,
    /// is (0803). An absolute module of the standard library is none. One that
    /// is neither beside a script nor at the top is taken from a source folder
    /// only when there is one such folder; a module of one name only from
    /// `src`, as it is often a package from outside.
    pub(crate) fn python_module(&self, file_id: i64, module: &str) -> Option<i64> {
        if module.starts_with('.') {
            return self.python_files(file_id, module).first().copied();
        }
        let top = module.split('.').next().unwrap_or(module);
        if is_python_stdlib(top) {
            return None;
        }
        let folder = parent(self.paths.get(&file_id)?);
        let is_package = |folder: &str| self.ids.contains_key(&in_folder(folder, "__init__.py"));
        let relative = module.replace('.', "/");
        let file_at = |root: &str| {
            let path = in_folder(root, &relative);
            [format!("{path}/__init__.py"), format!("{path}.py")]
                .iter()
                .find_map(|path| self.ids.get(path).copied())
        };
        // Python looks beside a script first; a file of a package is no script.
        let beside = (!folder.is_empty() && !is_package(folder)).then_some(folder);
        for root in beside.into_iter().chain([""]) {
            if let Some(file) = file_at(root) {
                return Some(file);
            }
            // The package is there and lacks the module.
            if self
                .ids
                .contains_key(&in_folder(root, &format!("{top}.py")))
                || is_package(&in_folder(root, top))
            {
                return None;
            }
        }
        let roots = self.python_roots(module);
        match roots.len() {
            1 => roots.first().and_then(|root| file_at(root)),
            _ => None,
        }
    }

    /// The one file that a script means by `module`: a relative path, or an
    /// alias that starts with `@/`, `~/` or `#/` (0803).
    pub(crate) fn script_module(&self, file_id: i64, module: &str) -> Option<i64> {
        if module.starts_with('.') {
            return self.script_files(file_id, module).first().copied();
        }
        if !["@/", "~/", "#/"].iter().any(|own| module.starts_with(own)) {
            return None;
        }
        let tail = alias_tail(module)?;
        let caller = self.paths.get(&file_id)?;
        let mut found = self.alias_files(tail);
        if roots_differ(&found) {
            self.keep_own_root(caller, &mut found);
        }
        if roots_differ(&found) {
            return None;
        }
        if found.iter().any(|f| !f.1) {
            found.retain(|f| !f.1);
        }
        match found.as_slice() {
            [(id, _, _)] => Some(*id),
            _ => None,
        }
    }

    /// The files that an alias with this tail can stand for, each with whether it
    /// is the `index` of a folder, and the folder that the alias would stand for.
    fn alias_files(&self, tail: &str) -> Vec<(i64, bool, &str)> {
        let last = tail.rsplit('/').next().unwrap_or(tail);
        let mut found = Vec::new();
        for id in self.script_ends.get(last).into_iter().flatten() {
            let Some(path) = self.paths.get(id).filter(|path| !is_mock(path)) else {
                continue;
            };
            if let Some(root) = root_before(path, tail, false) {
                found.push((*id, false, root));
            } else if let Some(root) = path
                .rsplit_once('.')
                .and_then(|(stem, _)| stem.strip_suffix("/index"))
                .and_then(|folder| folder_before(folder, tail))
            {
                found.push((*id, true, root));
            }
        }
        found
    }

    /// [`Self::script_module`] for an index that read no manifest (0889): an
    /// alias counts only when one folder can stand for it, as the manifests can
    /// choose another of several.
    pub(crate) fn sole_script_module(&self, file_id: i64, module: &str) -> Option<i64> {
        if !module.starts_with('.')
            && alias_tail(module).is_some_and(|tail| roots_differ(&self.alias_files(tail)))
        {
            return None;
        }
        self.script_module(file_id, module)
    }

    /// Whether one of the star imports of `file_id`, a path to a line, names a
    /// Python module of the project.
    pub(super) fn has_python_module(&self, file_id: i64, stars: &str) -> bool {
        stars.lines().any(|star| {
            let module = star.strip_suffix(".*").unwrap_or(star);
            self.python_modules.contains_key(module)
                || !self.python_files(file_id, module).is_empty()
        })
    }

    /// The indexed Rust files, by id and path.
    pub(super) fn rust_files(&self) -> impl Iterator<Item = (i64, &str)> {
        self.paths
            .iter()
            .filter(|(_, path)| path.ends_with(".rs"))
            .map(|(id, path)| (*id, path.as_str()))
    }

    /// Whether Cargo's layout makes this file the root of a crate.
    pub(super) fn is_crate_root(&self, file_id: i64) -> bool {
        self.rust.get(&file_id).is_some_and(|at| at.root)
    }

    /// The module of a file by Cargo's layout.
    pub(super) fn module_of(&self, file_id: i64) -> Option<&str> {
        self.rust.get(&file_id).map(|at| at.module.as_str())
    }

    /// The file of `#[path = "relative"] mod ..;` in `file_id`.
    pub(super) fn path_target(&self, file_id: i64, relative: &str) -> Option<i64> {
        let path = join(parent(self.paths.get(&file_id)?), relative)?;
        self.ids.get(&path).copied()
    }

    /// The files that `mod name;` in `file_id` can load. A file that `#[path]`
    /// loads looks beside itself, as a crate root and a `mod.rs` do.
    pub(crate) fn module_files(&self, file_id: i64, name: &str, loaded_by_path: bool) -> Vec<i64> {
        self.module_paths(file_id, name, loaded_by_path)
            .iter()
            .filter_map(|path| self.ids.get(path).copied())
            .collect()
    }

    /// The paths that `mod name;` in `file_id` is looked for at.
    pub(crate) fn module_paths(
        &self,
        file_id: i64,
        name: &str,
        loaded_by_path: bool,
    ) -> Vec<String> {
        let Some(path) = self.paths.get(&file_id) else {
            return Vec::new();
        };
        let folder = parent(path);
        let file_name = path.rsplit('/').next().unwrap_or(path);
        let stem = file_name.strip_suffix(".rs").unwrap_or(file_name);
        let beside = self.is_crate_root(file_id) || stem == "mod";
        let mut folders = Vec::new();
        if beside || loaded_by_path {
            folders.push(folder.to_string());
        }
        if !beside {
            folders.push(in_folder(folder, stem));
        }
        let name = name.strip_prefix("r#").unwrap_or(name);
        folders
            .iter()
            .flat_map(|folder| {
                [
                    in_folder(folder, &format!("{name}.rs")),
                    in_folder(folder, &format!("{name}/mod.rs")),
                ]
            })
            .collect()
    }

    /// The files that can hold the inline module `module`, with its name there.
    fn files_around<'m>(&self, krate: &str, module: &'m str) -> Vec<(i64, &'m str)> {
        let mut above = module;
        while let Some((shorter, _)) = above.rsplit_once("::") {
            above = shorter;
            let key = (krate.to_string(), above.to_string());
            if let Some(files) = self.modules.get(&key) {
                let inner = &module[above.len() + 2..];
                return files.iter().map(|file_id| (*file_id, inner)).collect();
            }
        }
        Vec::new()
    }

    /// Read the path of a `use` declaration of `file_id`.
    fn read_use(&self, file_id: i64, source_path: &str, bindings: &FileBindings) -> UsePath {
        let mut path: Vec<&str> = source_path.split("::").filter(|s| !s.is_empty()).collect();
        // `use path::{self}` binds the last segment of `path`.
        if path.len() > 1 && path.last() == Some(&"self") {
            path.pop();
        }
        let Some((&name, parents)) = path.split_last() else {
            return UsePath::Unknown;
        };
        let Some(&first) = parents.first() else {
            return UsePath::Unknown;
        };
        let here = self.rust.get(&file_id);
        let local = |krate: &str, modules: Vec<String>| UsePath::Local {
            name: name.to_string(),
            modules: modules
                .into_iter()
                .map(|module| (krate.to_string(), module))
                .collect(),
        };

        if first == "crate" {
            return match here {
                Some(here) => local(&here.krate, vec![module_below("crate", &parents[1..])]),
                None => UsePath::Unknown,
            };
        }
        if matches!(first, "self" | "super") {
            let Some(here) = here else {
                return UsePath::Unknown;
            };
            let own = if here.root { "crate" } else { &here.module };
            // As in `resolve_through_use`: a `super` may only lead out of an
            // inline module, so every reading is tried.
            let supers = path.iter().take_while(|s| **s == "super").count();
            let mut modules = Vec::new();
            for skipped in 0..=supers {
                let mut reading = path[skipped..].to_vec();
                if supers > 0 && skipped == supers {
                    reading.insert(0, "self");
                }
                let Some((base, lookup)) = expand_rooted_callee(&reading, Some(own)) else {
                    continue;
                };
                if let Some((_, between)) = lookup.split_last() {
                    let between: Vec<&str> = between.iter().map(String::as_str).collect();
                    modules.push(module_below(&base, &between));
                }
            }
            return local(&here.krate, modules);
        }

        let binding = bindings.get(&file_id).and_then(|b| b.get(first));
        match binding {
            // `mod child;` of this file.
            Some(b) if matches!(b.binding_kind.as_str(), "mod" | "mod_inline") => {
                return match here {
                    Some(here) => {
                        let own = if here.root { "crate" } else { &here.module };
                        local(&here.krate, vec![module_below(own, parents)])
                    }
                    None => UsePath::Unknown,
                };
            }
            // Another import brought the first segment in.
            Some(b) if b.source_path.trim_end_matches("::self") != first => {
                return UsePath::Unknown;
            }
            _ => {}
        }
        if matches!(first, "std" | "core" | "alloc" | "proc_macro") {
            return UsePath::External;
        }
        let Some(package) = self
            .package_of
            .get(&file_id)
            .and_then(|folder| self.packages.get(folder))
        else {
            return UsePath::Unknown;
        };
        let module = module_below("crate", &parents[1..]);
        if first == package.lib_name {
            return local(&package.lib_dir, vec![module]);
        }
        match package.dependencies.get(first) {
            Some(None) => UsePath::External,
            Some(Some(folder)) => match self.packages.get(folder) {
                Some(other) => local(&other.lib_dir, vec![module]),
                None => UsePath::Unknown,
            },
            None => UsePath::Unknown,
        }
    }
}

/// The paths that a relative script import of `module` in `caller` is looked for
/// at, the one meant first. None for a bare specifier: a package, or an alias of
/// a `tsconfig`.
pub(crate) fn script_paths(caller: &str, module: &str) -> Vec<String> {
    let relative =
        matches!(module, "." | "..") || module.starts_with("./") || module.starts_with("../");
    if !relative {
        return Vec::new();
    }
    let Some(base) = join(parent(caller), module) else {
        return Vec::new();
    };
    // TypeScript writes `x.ts` as `./x.js` and `x.mts` as `./x.mjs`.
    let sources: &[&str] = match base.rsplit_once('.') {
        Some((_, "js")) => &["ts", "tsx"],
        Some((_, "jsx")) => &["tsx", "ts"],
        Some((_, "mjs")) => &["mts"],
        Some((_, "cjs")) => &["cts"],
        _ => &[],
    };
    let stem = base.rsplit_once('.').map_or("", |(stem, _)| stem);
    let mut paths: Vec<String> = sources
        .iter()
        .map(|extension| format!("{stem}.{extension}"))
        .collect();
    // It takes the source before the file built from it; Node reads what is
    // written there.
    let typescript = [".ts", ".tsx", ".mts", ".cts"]
        .iter()
        .any(|end| caller.ends_with(end));
    let at = if typescript { paths.len() } else { 0 };
    paths.insert(at, base.clone());
    // `./x` is a file before it is a folder; `./` and `..` are folders.
    if !matches!(module.rsplit('/').next(), Some("" | "." | "..")) {
        paths.extend(SCRIPT_EXTENSIONS.map(|extension| format!("{base}.{extension}")));
    }
    paths.extend(
        SCRIPT_EXTENSIONS.map(|extension| in_folder(&base, &["index.", extension].concat())),
    );
    paths
}

/// The paths without extension that the Python module `module` in `caller` can
/// stand at. A relative module counts from the folder of the file. An absolute
/// one is looked for there and at the top of the repository.
pub(crate) fn python_bases(caller: &str, module: &str) -> Vec<String> {
    let rest = module.trim_start_matches('.');
    let dots = module.len() - rest.len();
    let folder = parent(caller);
    let mut bases = Vec::new();
    if dots == 0 {
        bases.push(folder.to_string());
        if !folder.is_empty() {
            bases.push(String::new());
        }
    } else {
        let Some(base) = join(folder, &"../".repeat(dots - 1)) else {
            return Vec::new();
        };
        bases.push(base);
    }
    let rest = rest.replace('.', "/");
    bases.iter().filter_map(|base| join(base, &rest)).collect()
}

/// The folder of `path`; empty at the top of the repository.
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn in_folder(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// `relative` read from `folder`; `None` when it leaves the repository.
pub(crate) fn join(folder: &str, relative: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|s| !s.is_empty()).collect();
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn module_below(base: &str, segments: &[&str]) -> String {
    let mut module = base.to_string();
    for segment in segments {
        module.push_str("::");
        module.push_str(segment);
    }
    module
}

/// The crate and module of a Rust file by Cargo's layout. `None` for a file
/// outside `src`, `tests`, `benches` and `examples`.
fn locate(path: &str, package: Option<&str>, ids: &HashMap<String, i64>) -> Option<Location> {
    let stem = path.strip_suffix(".rs")?;
    let parts: Vec<&str> = stem.split('/').collect();
    // Without a manifest the package is the folder above the first of these.
    let start = match package {
        Some("") => 0,
        Some(package) => package.split('/').count(),
        None => parts
            .iter()
            .position(|p| matches!(*p, "src" | "tests" | "benches" | "examples"))?,
    };
    let folder = parts.get(..start)?.join("/");
    let (&top, rest) = parts.get(start..)?.split_first()?;
    let (&first, below) = rest.split_first()?;
    let top_folder = in_folder(&folder, top);
    let at = |krate: String, segments: &[&str], entry: &[&str]| {
        let segments = match segments.split_last() {
            Some((&"mod", parents)) => parents,
            Some((last, [])) if entry.contains(last) => &[],
            _ => segments,
        };
        Some(Location {
            krate,
            module: module_below("crate", segments),
            root: segments.is_empty(),
        })
    };

    match top {
        "src" if first == "bin" && !below.is_empty() => match below {
            [_] => Some(Location {
                krate: path.to_string(),
                module: "crate".to_string(),
                root: true,
            }),
            [program, inside @ ..] => at(
                in_folder(&top_folder, &format!("bin/{program}")),
                inside,
                &["main"],
            ),
            [] => None,
        },
        "src" => at(top_folder, rest, &["lib", "main"]),
        // A program of one file. As a target module it is the file of that
        // name, so that `mod common;` of a neighbour reaches it.
        "tests" | "benches" | "examples" if below.is_empty() => Some(Location {
            krate: top_folder,
            module: module_below("crate", rest),
            root: true,
        }),
        "tests" | "benches" | "examples" => {
            let program = in_folder(&top_folder, first);
            if ids.contains_key(&in_folder(&program, "main.rs")) {
                at(program, below, &["main"])
            } else {
                at(top_folder, rest, &[])
            }
        }
        _ => None,
    }
}

/// The packages of the manifests, by folder.
fn packages(manifests: &HashMap<String, toml::Table>) -> HashMap<String, Package> {
    let mut packages = HashMap::new();
    for (folder, manifest) in manifests {
        let Some(name) = manifest
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
        else {
            continue;
        };
        let lib = manifest.get("lib");
        let lib_name = lib
            .and_then(|l| l.get("name"))
            .and_then(toml::Value::as_str)
            .unwrap_or(name)
            .replace('-', "_");
        let lib_path = lib
            .and_then(|l| l.get("path"))
            .and_then(toml::Value::as_str)
            .unwrap_or("src/lib.rs");
        let lib_dir = join(folder, parent(lib_path)).unwrap_or_default();

        let targets = manifest
            .get("target")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|t| t.values())
            .filter_map(toml::Value::as_table);
        let mut dependencies: HashMap<String, Option<String>> = HashMap::new();
        for table in std::iter::once(manifest).chain(targets) {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                let Some(list) = table.get(kind).and_then(toml::Value::as_table) else {
                    continue;
                };
                for (key, value) in list {
                    let local = dependency_folder(manifests, folder, key, value);
                    // A `[lib] name` of its own, unless the dependency is renamed.
                    let lib_name = local
                        .as_ref()
                        .filter(|_| value.get("package").is_none())
                        .and_then(|f| manifests.get(f))
                        .and_then(|m| m.get("lib"))
                        .and_then(|l| l.get("name"))
                        .and_then(toml::Value::as_str);
                    for name in std::iter::once(key.as_str()).chain(lib_name) {
                        let entry = dependencies.entry(name.replace('-', "_")).or_default();
                        if local.is_some() {
                            entry.clone_from(&local);
                        }
                    }
                }
            }
        }
        packages.insert(
            folder.clone(),
            Package {
                lib_name,
                lib_dir,
                dependencies,
            },
        );
    }
    packages
}

/// The folder of a `path` dependency, also one that the workspace declares.
fn dependency_folder(
    manifests: &HashMap<String, toml::Table>,
    folder: &str,
    key: &str,
    value: &toml::Value,
) -> Option<String> {
    if let Some(path) = value.get("path").and_then(toml::Value::as_str) {
        return join(folder, path);
    }
    if value.get("workspace").and_then(toml::Value::as_bool) != Some(true) {
        return None;
    }
    let mut above = folder;
    loop {
        if let Some(workspace) = manifests.get(above).and_then(|m| m.get("workspace")) {
            let path = workspace.get("dependencies")?.get(key)?.get("path")?;
            return join(above, path.as_str()?);
        }
        if above.is_empty() {
            return None;
        }
        above = parent(above);
    }
}

/// The callables of this name in the caller's language that are not methods.
pub(super) fn functions<'a>(input: &ResolveInput<'a>, name: &str) -> Vec<&'a ResolveCandidate> {
    let candidates = input
        .candidates_by_bare_name
        .get(name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut matches = input.callable(candidates);
    matches.retain(|c| !c.qualified_name.contains('.'));
    matches
}

/// The functions `name` of the module `module`, `crate::imp::small`, of the crate
/// `krate`, and with a type at its end the methods of that type (0806). The
/// module can be a file or stand in one.
pub(super) fn functions_in<'a>(
    input: &ResolveInput<'a>,
    index: &ImportIndex,
    krate: &str,
    module: &str,
    name: &str,
) -> Vec<&'a ResolveCandidate> {
    let method = module
        .rsplit_once("::")
        .map(|(module, type_name)| (module, format!("{type_name}.{name}")));
    let mut found: Vec<&ResolveCandidate> = input
        .candidates_by_bare_name
        .get(name)
        .into_iter()
        .flatten()
        .filter(|c| super::is_callable_kind(&c.symbol_kind) && !input.minified(c.file_id))
        .collect();
    found.retain(|c| {
        let module = if !c.qualified_name.contains('.') {
            module
        } else if let Some((above, method)) = &method
            && c.qualified_name == *method
        {
            *above
        } else {
            return false;
        };
        let Some(at) = index.rust.get(&c.file_id).filter(|at| at.krate == krate) else {
            return false;
        };
        // What follows the module of the file is the inline module.
        let inline = |file: &str| match module.strip_prefix(file)? {
            "" => Some(""),
            rest => rest.strip_prefix("::"),
        };
        // Only the file itself calls the root of a program `crate`.
        let as_root = at.root && c.file_id == input.caller_file_id;
        let stands_in = [inline(&at.module), inline("crate").filter(|_| as_root)];
        let Some(reach) = input.reach else {
            return false;
        };
        let mut modules = reach.facts.inline_modules(c.symbol_id);
        // `one::help` inside a function has no module.
        let nested = c.qualified_name.contains("::")
            && reach.facts.inline_modules(c.symbol_id).all(str::is_empty);
        !nested
            && modules.any(|own| stands_in.contains(&Some(own)))
            && reach.allows(c, input.caller_file_id)
    });
    found
}

/// The functions `name` of the file when it has several and each stands in an
/// inline module: then the name alone says nothing (0806).
fn twins<'a>(input: &ResolveInput<'a>, file_id: i64, name: &str) -> Vec<&'a ResolveCandidate> {
    let Some(reach) = input.reach else {
        return Vec::new();
    };
    let named = input.candidates_by_bare_name.get(name);
    let mut found: Vec<&ResolveCandidate> = named
        .into_iter()
        .flatten()
        .filter(|c| {
            c.file_id == file_id
                && super::is_callable_kind(&c.symbol_kind)
                && !c.qualified_name.contains('.')
                && reach.facts.only_in_modules(c.symbol_id)
        })
        .collect();
    if found.len() < 2 {
        found.clear();
    }
    found
}

/// Which of its [`twins`] the file itself passes on, with `pub use safe::open`
/// or `pub use safe::*`. `None` when it has none.
fn passed_on(input: &ResolveInput<'_>, file_id: i64, name: &str) -> Option<ResolveResult> {
    if twins(input, file_id, name).is_empty() {
        return None;
    }
    let at = input.imports?.index.rust.get(&file_id)?;
    given_by(input, &at.krate, &at.module, name)
}

/// The function that the module, a file or one inside a file, has under `name`.
fn given_by(
    input: &ResolveInput<'_>,
    krate: &str,
    module: &str,
    name: &str,
) -> Option<ResolveResult> {
    let imports = input.imports?;
    let modules = [(krate.to_string(), module.to_string())];
    let mut found = Found::default();
    declared(
        input,
        imports,
        name,
        &modules,
        0,
        &mut HashSet::new(),
        &mut found,
    );
    found.functions.sort_by_key(|c| c.symbol_id);
    found.functions.dedup_by_key(|c| c.symbol_id);
    Some(match found.functions.as_slice() {
        [one] => resolved(one),
        [] => unresolved(input.callee_name),
        _ => ambiguous(input.callee_name),
    })
}

/// The functions that the globs of the calling file give for its plain call:
/// `use crate::net::aio::*;` names the module of one of several [`twins`]. The
/// nearest glob that has the function decides.
fn by_globs<'a>(input: &ResolveInput<'a>) -> Vec<&'a ResolveCandidate> {
    let name = input.callee_name;
    if name.contains([':', '.']) {
        return Vec::new();
    }
    for globs in inline::globs_in_sight(input) {
        let mut found: Vec<&ResolveCandidate> = globs
            .into_iter()
            .filter_map(|glob| glob.strip_suffix("::*"))
            .map(|module| used_functions(input, &format!("{module}::{name}")))
            // Several are twins that the other file keeps to itself.
            .filter(|given| given.len() == 1)
            .flatten()
            .collect();
        if !found.is_empty() {
            found.sort_by_key(|c| c.symbol_id);
            found.dedup_by_key(|c| c.symbol_id);
            return found;
        }
    }
    Vec::new()
}

/// `found` was chosen by its name alone. If it is one of several [`twins`], the
/// globs of the calling file decide, else the file that has them.
pub(super) fn settled(input: &ResolveInput<'_>, found: &ResolveCandidate) -> ResolveResult {
    if found.qualified_name.contains('.') {
        return resolved(found);
    }
    let of_file = twins(input, found.file_id, &found.symbol_name);
    if !of_file.iter().any(|c| c.symbol_id == found.symbol_id) {
        return resolved(found);
    }
    if found.file_id != input.caller_file_id
        && let [one] = by_globs(input).as_slice()
    {
        return resolved(one);
    }
    passed_on(input, found.file_id, &found.symbol_name)
        .unwrap_or_else(|| ambiguous(input.callee_name))
}

/// The function that the path of a Rust call names (0806), such as
/// `super::small::add` or `imp::large::add` after `use crate::imp;`. The path is
/// read from the module that the call is in. `None` leaves it to the other rules.
pub(super) fn resolve_path(input: &ResolveInput<'_>, normalized: &str) -> Option<ResolveResult> {
    let index = input.imports?.index;
    let krate = &index.rust.get(&input.caller_file_id)?.krate;
    let own = index.own_module(input.caller_file_id)?;
    let (path, name) = normalized.rsplit_once('.')?;
    let path = path.replace('.', "::");
    let around = input.reach?.around.modules.as_str();
    let here = match around {
        "" => own.to_string(),
        _ => module_below(own, &[around]),
    };

    // A module can pass on the function of one inside it.
    let of_module = |module: &str| {
        if let Some(files) = index.modules.get(&(krate.clone(), module.to_string())) {
            return files
                .iter()
                .find_map(|file_id| passed_on(input, *file_id, name));
        }
        // Here only a function that it does pass on is an answer.
        let around = index.files_around(krate, module);
        let mut around = around.into_iter().map(|(file_id, _)| file_id);
        around
            .any(|file_id| !twins(input, file_id, name).is_empty())
            .then(|| given_by(input, krate, module, name))
            .flatten()
            .filter(|given| given.status == ResolutionStatus::Resolved)
    };
    // The function of the module that `path`, written in `from`, names.
    let find = |from: &str, path: &str| {
        let module = module_from(from, path)?;
        let mut found = functions_in(input, index, krate, &module, name);
        // `main.rs` and `lib.rs` are both `crate`.
        if found.len() > 1 {
            found.retain(|c| c.file_id == input.caller_file_id);
        }
        match found.as_slice() {
            [one] => Some(resolved(one)),
            [] => of_module(&module),
            _ => None,
        }
    };

    let (first, rest) = path.split_once("::").unwrap_or((&path, ""));
    let bound = input
        .caller_bindings
        .get(first)
        .filter(|binding| is_use(binding));
    // What the module of the call has. The methods that this file gives to a type
    // from elsewhere are not all that it has: `Type::f(self)` in `impl Trait for
    // Type` calls the own `f` of the type. So such a method must be the only one.
    let beside = || {
        let module = module_from(&here, &path)?;
        let mut found = functions_in(input, index, krate, &module, name);
        // `main.rs` and `lib.rs` are both `crate`.
        if found.len() > 1 {
            found.retain(|c| c.file_id == input.caller_file_id);
        }
        let found = match found.as_slice() {
            [one] => *one,
            [] => return of_module(&module),
            _ => return None,
        };
        let sure = match found.qualified_name.rsplit_once('.') {
            None => true,
            Some((type_name, _)) if input.file_declares(found.file_id, type_name) => true,
            Some(_) if bound.is_some_and(|binding| !binding.is_local) => false,
            Some(_) => {
                let named = input.candidates_by_qualified.get(&found.qualified_name);
                let mut others = named.into_iter().flatten().filter(|c| {
                    c.symbol_id != found.symbol_id
                        && super::is_callable_kind(&c.symbol_kind)
                        && index
                            .rust
                            .get(&c.file_id)
                            .is_some_and(|at| at.krate == *krate)
                });
                others.next().is_none()
            }
        };
        sure.then(|| resolved(found))
    };
    if bound.is_none()
        && let Some(found) = beside()
    {
        return Some(found);
    }
    if matches!(first, "crate" | "self" | "super") {
        return None;
    }
    // The bindings do not say in which module of the file a `use` stands.
    let mut froms = vec![here.as_str(), own];
    froms.dedup();
    let through = |used: &str| {
        let used = match rest {
            "" => used.to_string(),
            rest => format!("{used}::{rest}"),
        };
        froms.iter().find_map(|from| find(from, &used))
    };
    if let Some(binding) = bound {
        let taken = |used: &str| through(used.strip_suffix("::self").unwrap_or(used));
        if binding.binding_kind == "use" {
            return taken(&binding.source_path).or_else(beside);
        }
        // Two `use` of the file give the name to different things: the nearest
        // to the call decides, also when it leads out of the project. Only when
        // the rows say that none is in sight can the name come with a glob.
        let nearest = inline::in_sight(input, first);
        if nearest.is_empty() {
            return beside();
        }
        if let Some(used) = nearest.into_iter().find(|used| !used.is_empty()) {
            // Two in one place are for different builds, such as `cfg(test)`:
            // the call has a target only when both name the same function.
            let mut found = used.into_iter().map(taken);
            let first = found.next()?;
            let id = |result: &Option<ResolveResult>| {
                result.as_ref().and_then(|result| result.callee_symbol_id)
            };
            if found.any(|other| id(&other) != id(&first)) {
                return None;
            }
            return first.or_else(beside);
        }
        if let Some(found) = beside() {
            return Some(found);
        }
    }
    inline::globs_in_sight(input)
        .into_iter()
        .flatten()
        .filter_map(|glob| glob.strip_suffix("::*"))
        .find_map(|glob| through(&format!("{glob}::{first}")))
}

/// The module that `path`, written in the module `from`, names.
fn module_from(from: &str, path: &str) -> Option<String> {
    if path == "crate" || path.starts_with("crate::") {
        return Some(path.to_string());
    }
    let mut parts: Vec<&str> = from.split("::").collect();
    for part in path.split("::") {
        match part {
            "self" => {}
            "super" => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("::"))
}

/// The functions that the `use path` of the calling file leads to in other
/// files; none when the path ends elsewhere or cannot be told.
pub(super) fn used_functions<'a>(
    input: &ResolveInput<'a>,
    path: &str,
) -> Vec<&'a ResolveCandidate> {
    let mut found = Found::default();
    if let Some(imports) = input.imports
        && let UsePath::Local { name, modules } =
            imports
                .index
                .read_use(input.caller_file_id, path, imports.bindings)
    {
        let mut seen = HashSet::new();
        declared(input, imports, &name, &modules, 0, &mut seen, &mut found);
    }
    found.functions
}

/// The function that a name stands for where it is handed over (0797): what the
/// file declares or imports, as for a JSX tag, or the one function that a Rust
/// path names. A function that only shares the name is never the answer.
pub(crate) fn resolve_value(input: ResolveInput<'_>) -> ResolveResult {
    let original = input.callee_name;
    if original.contains('.') {
        // A path of a script or of Python goes through a module or nowhere
        // (0803): never by the name of a method.
        if matches!(
            input.family(input.caller_file_id),
            Some(Family::Python | Family::Script)
        ) {
            return super::module_calls::resolve_module_call(&input, false)
                .unwrap_or_else(|| unresolved(original));
        }
        return super::resolve_callee(input);
    }
    if let Some(reach) = input.reach
        && let Some(result) = super::resolve_own_module(&input, original, &reach.around.scope)
    {
        return result;
    }
    if let Some(result) = super::inline::resolve_inline(&input, original) {
        return result;
    }
    // A bare name is never a method, so `save` of an object literal is not one.
    let mut own = functions(&input, original);
    own.retain(|c| c.file_id == input.caller_file_id && c.symbol_kind == "Function");
    match own.as_slice() {
        [] => resolve_import(&input, original, false).unwrap_or_else(|| unresolved(original)),
        [one] => settled(&input, one),
        _ => ambiguous(original),
    }
}

/// The answer for the plain call `name(..)` when an import of the calling file
/// decides it. With `by_name`, a Rust `use` that leads to no function can still
/// take the only one of the name.
pub(super) fn resolve_import(
    input: &ResolveInput<'_>,
    name: &str,
    by_name: bool,
) -> Option<ResolveResult> {
    let imports = input.imports?;
    let binding = input.caller_bindings.get(name)?;
    // A function of the calling file is another reading of the name; the
    // lookup by name prefers it.
    if !binding.is_enumerable
        || functions(input, name)
            .iter()
            .any(|c| c.file_id == input.caller_file_id)
    {
        return None;
    }
    let source = binding.source_path.as_str();
    let family = input.family(input.caller_file_id)?;
    // `import name from ..` or `name = require(..)` of a module that is a
    // function (0814).
    if family == Family::Script
        && matches!(binding.binding_kind.as_str(), "import" | ASSIGNED)
        && let Some(found) = whole_module(source).and_then(|module| module_itself(input, module))
    {
        return Some(found);
    }
    match (family, binding.binding_kind.as_str()) {
        (Family::Rust, "use") => resolve_rust(input, imports, name, source, by_name),
        (Family::Script, "import") => resolve_script(input, imports.index, name, source),
        (Family::Python, "from_import") => resolve_python(input, imports, name, source),
        (Family::Script, ASSIGNED) => {
            // The module can pass on its own name, as a barrel does. A new
            // name, or `require('./a')` as the function, is that file's or none,
            // unless it is the `index` file at the top: its folder is everything.
            let passed_on = match source.split_once('#') {
                Some((_, member)) => member == name,
                None => {
                    !source.starts_with('.')
                        || imports.index.is_top_entry(input.caller_file_id, source)
                }
            };
            resolve_script(input, imports.index, name, source)
                .or_else(|| (!passed_on).then(|| unresolved(name)))
        }
        (Family::Python, ASSIGNED) => resolve_python(input, imports, name, source)
            .or_else(|| (source.rsplit('.').next() != Some(name)).then(|| unresolved(name))),
        _ => None,
    }
}

/// The module of an import `source` when its name stands for the whole of it.
fn whole_module(source: &str) -> Option<&str> {
    match source.split_once('#') {
        Some((module, member)) => (member == "default").then_some(module),
        None => Some(source),
    }
}

/// The function that the module `module` of the calling file is (0814). `None`
/// when it is none, or it is not sure which file is meant.
fn module_itself(input: &ResolveInput<'_>, module: &str) -> Option<ResolveResult> {
    let index = input.imports?.index;
    let file = index.only_script_file(input.caller_file_id, module)?;
    function_of_module(input, file).map(resolved)
}

fn only(found: Vec<&ResolveCandidate>) -> Option<&ResolveCandidate> {
    match found.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// The function that the file `file_id` gives out as itself, by its row
/// [`GIVEN_ITSELF`].
pub(super) fn function_of_module<'a>(
    input: &ResolveInput<'a>,
    file_id: i64,
) -> Option<&'a ResolveCandidate> {
    let row = input.imports?.bindings.get(&file_id)?.get(GIVEN_ITSELF)?;
    let in_file = |name: &str| {
        let mut found = functions(input, name);
        found.retain(|c| c.file_id == file_id && c.symbol_kind == "Function");
        only(found)
    };
    let mut line = row.source_path.split('\t');
    match (line.next()?, line.next()?) {
        ("def", name) => in_file(name),
        ("expr", own) => written_function(input, file_id, own).or_else(|| in_file(line.next()?)),
        _ => None,
    }
}

/// The function of the file `file_id` that `module.exports = ..` writes, with its
/// own name `own`: it goes by that name, or by `default`.
fn written_function<'a>(
    input: &ResolveInput<'a>,
    file_id: i64,
    own: &str,
) -> Option<&'a ResolveCandidate> {
    [own, "default"].into_iter().find_map(|name| {
        let named = input.candidates_by_bare_name.get(name)?;
        let mut found = input.callable(named);
        found.retain(|c| c.file_id == file_id && is_default_export(c));
        only(found)
    })
}

/// `require('./module')(..)` (0814).
pub(crate) fn resolve_required(input: &ResolveInput<'_>, module: &str) -> ResolveResult {
    module_itself(input, module).unwrap_or_else(|| unresolved(input.callee_name))
}

/// The own name of the module function, used inside it (0814).
pub(crate) fn resolve_itself(mut input: ResolveInput<'_>) -> ResolveResult {
    // In `module.exports = exports.go = function go() {}` the own name is seen,
    // though the file has no name `go` (0802).
    input.reach = None;
    let file = input.caller_file_id;
    written_function(&input, file, input.callee_name)
        .or_else(|| function_of_module(&input, file))
        .map_or_else(|| unresolved(input.callee_name), resolved)
}

fn resolve_rust(
    input: &ResolveInput<'_>,
    imports: Imports<'_>,
    original: &str,
    source: &str,
    by_name: bool,
) -> Option<ResolveResult> {
    let (name, modules) =
        match imports
            .index
            .read_use(input.caller_file_id, source, imports.bindings)
        {
            UsePath::Unknown => return None,
            UsePath::External => return Some(unresolved(original)),
            UsePath::Local { name, modules } => (name, modules),
        };

    let mut found = Found::default();
    let mut seen = HashSet::new();
    declared(input, imports, &name, &modules, 0, &mut seen, &mut found);
    found.functions.sort_by_key(|c| c.symbol_id);
    found.functions.dedup_by_key(|c| c.symbol_id);
    match found.functions.as_slice() {
        [one] => return Some(resolved(one)),
        [_, ..] => return Some(ambiguous(original)),
        [] if found.external || !by_name => return Some(unresolved(original)),
        [] => {}
    }

    // A `pub use` that the index does not show, such as `pub use child::*`.
    let mut anywhere = functions(input, &name);
    anywhere.retain(|c| input.reaches(c));
    Some(match anywhere.as_slice() {
        [] => unresolved(original),
        [one] => settled(input, one),
        _ => {
            let below: Vec<&ResolveCandidate> = anywhere
                .iter()
                .copied()
                .filter(|c| {
                    imports.index.rust.get(&c.file_id).is_some_and(|at| {
                        modules.iter().any(|(krate, module)| {
                            at.krate == *krate
                                && at
                                    .module
                                    .strip_prefix(module.as_str())
                                    .is_some_and(|rest| rest.starts_with("::"))
                        })
                    })
                })
                .collect();
            match below.as_slice() {
                [one] => settled(input, one),
                _ => ambiguous(original),
            }
        }
    })
}

/// Collect the functions `name` that the modules declare, or that a `use` of
/// theirs names.
fn declared<'a>(
    input: &ResolveInput<'a>,
    imports: Imports<'_>,
    name: &str,
    modules: &[(String, String)],
    depth: usize,
    seen: &mut HashSet<(String, String, String)>,
    found: &mut Found<'a>,
) {
    for (krate, module) in modules {
        if !seen.insert((krate.clone(), module.clone(), name.to_string())) {
            continue;
        }
        let before = found.functions.len();
        let exact = functions_in(input, imports.index, krate, module, name);
        found.functions.extend(
            exact
                .into_iter()
                .filter(|c| !c.qualified_name.contains('.')),
        );
        if found.functions.len() > before {
            continue;
        }
        let files = imports.index.modules.get(&(krate.clone(), module.clone()));
        let files = files.map(Vec::as_slice).unwrap_or_default();
        if files.is_empty() {
            for (file_id, inner) in imports.index.files_around(krate, module) {
                if depth < MAX_RE_EXPORTS && !twins(input, file_id, name).is_empty() {
                    let place = (file_id, inner);
                    taken(input, imports, name, place, depth, seen, found);
                }
            }
            continue;
        }
        let twins: Vec<&ResolveCandidate> = files
            .iter()
            .flat_map(|file_id| twins(input, *file_id, name))
            .collect();
        let twin_ids: HashSet<i64> = twins.iter().map(|twin| twin.symbol_id).collect();
        found
            .functions
            .extend(functions(input, name).into_iter().filter(|c| {
                !twin_ids.contains(&c.symbol_id)
                    && imports
                        .index
                        .rust
                        .get(&c.file_id)
                        .is_some_and(|at| at.krate == *krate && at.module == *module)
            }));
        if found.functions.len() > before || depth == MAX_RE_EXPORTS {
            continue;
        }
        if !twins.is_empty() {
            for file_id in files {
                taken(input, imports, name, (*file_id, ""), depth, seen, found);
            }
            if found.functions.len() == before && !found.external {
                found.functions.extend(twins);
            }
            continue;
        }
        for file_id in files {
            let Some(binding) = imports.bindings.get(file_id).and_then(|b| b.get(name)) else {
                continue;
            };
            if binding.binding_kind != "use" {
                continue;
            }
            match imports
                .index
                .read_use(*file_id, &binding.source_path, imports.bindings)
            {
                UsePath::Unknown => {}
                UsePath::External => found.external = true,
                UsePath::Local {
                    name: next,
                    modules,
                } => declared(input, imports, &next, &modules, depth + 1, seen, found),
            }
        }
    }
}

/// Collect what a `use` of the module `inner` of the file, `""` for the file
/// itself, gives for `name`, one of its [`twins`]: `pub use safe::open`, else
/// `pub use safe::*`. A `use` of another module, as of the tests, says nothing.
fn taken<'a>(
    input: &ResolveInput<'a>,
    imports: Imports<'_>,
    name: &str,
    (file_id, inner): (i64, &str),
    depth: usize,
    seen: &mut HashSet<(String, String, String)>,
    found: &mut Found<'a>,
) {
    let Some(own) = imports.index.own_module(file_id) else {
        return;
    };
    let before = found.functions.len();
    for path in inline::paths_of(imports.bindings, file_id, own, inner, name) {
        match imports.index.read_use(file_id, &path, imports.bindings) {
            UsePath::Unknown => {}
            UsePath::External => found.external = true,
            UsePath::Local { name, modules } => {
                declared(input, imports, &name, &modules, depth + 1, seen, found);
            }
        }
    }
    if found.external || found.functions.len() > before {
        return;
    }
    let globs = inline::paths_of(imports.bindings, file_id, own, inner, "*");
    for path in globs.iter().filter_map(|glob| glob.strip_suffix("::*")) {
        let path = format!("{path}::{name}");
        let used = imports.index.read_use(file_id, &path, imports.bindings);
        if let UsePath::Local { name, modules } = used {
            // Several are twins that the other file keeps to itself.
            let mut given = Found::default();
            declared(input, imports, &name, &modules, depth + 1, seen, &mut given);
            if let [one] = given.functions.as_slice() {
                found.functions.push(one);
            }
        }
    }
}

/// The answer among the functions `name` of the files an import leads to.
/// `entry_stem` names the file that stands for its folder.
fn pick_in_files(
    input: &ResolveInput<'_>,
    index: &ImportIndex,
    original: &str,
    name: &str,
    files: &[i64],
    entry_stem: &str,
) -> Option<ResolveResult> {
    if files.is_empty() {
        return None;
    }
    let all = functions(input, name);
    let own: Vec<&ResolveCandidate> = all
        .iter()
        .copied()
        .filter(|c| files.contains(&c.file_id))
        .collect();
    match own.as_slice() {
        [one] => return Some(resolved(one)),
        [_, ..] => return Some(ambiguous(original)),
        [] => {}
    }
    // An `index` or `__init__` file may pass on a function of its folder.
    let folders: Vec<String> = files
        .iter()
        .filter_map(|id| index.paths.get(id))
        .filter(|path| {
            Path::new(path.as_str())
                .file_stem()
                .is_some_and(|stem| stem == entry_stem)
        })
        .map(|path| format!("{}/", parent(path)))
        .collect();
    let below: Vec<&ResolveCandidate> = all
        .into_iter()
        .filter(|c| {
            index
                .paths
                .get(&c.file_id)
                .is_some_and(|path| folders.iter().any(|folder| path.starts_with(folder)))
        })
        .collect();
    match below.as_slice() {
        [one] => Some(resolved(one)),
        _ => None,
    }
}

/// `import { name } from './module'`, stored as `./module#name`, or from an alias
/// of a `tsconfig`.
fn resolve_script(
    input: &ResolveInput<'_>,
    index: &ImportIndex,
    original: &str,
    source: &str,
) -> Option<ResolveResult> {
    // A default import has no name of its own; the function often shares it.
    let (module, name) = source.split_once('#').unwrap_or((source, original));
    if module.starts_with('.') {
        let files = index.script_files(input.caller_file_id, module);
        // A missing file: not a function elsewhere that shares the name (0799).
        let Some(file) = files.get(..1) else {
            return Some(unresolved(original));
        };
        return pick_in_files(input, index, original, name, file, "index");
    }
    if is_node_module(module) {
        return Some(unresolved(original));
    }
    alias_tail(module)
        .and_then(|tail| resolve_alias(input, index, original, name, module, tail))
        // Nor is a package from outside (0799).
        .or_else(|| (!index.may_be_of_the_project(module)).then(|| unresolved(original)))
}

/// The function `name` in a file at the end of the alias, else below the folder at
/// its end. An alias such as `@/` stands for a folder of the caller's own project,
/// see [`ImportIndex::keep_own_root`]; when two are possible, none is taken.
fn resolve_alias(
    input: &ResolveInput<'_>,
    index: &ImportIndex,
    original: &str,
    name: &str,
    module: &str,
    tail: &str,
) -> Option<ResolveResult> {
    let path = |c: &ResolveCandidate| index.paths.get(&c.file_id).map_or("", String::as_str);
    let all = functions(input, name);
    // Each with the folder that the alias would stand for.
    let mut found: Vec<(&ResolveCandidate, bool, &str)> = Vec::new();
    for in_folder in [false, true] {
        for c in all.iter().copied().filter(|c| !is_mock(path(c))) {
            if let Some(root) = root_before(path(c), tail, in_folder) {
                found.push((c, in_folder, root));
            }
        }
    }
    if ["@/", "~/", "#/"].iter().any(|own| module.starts_with(own))
        && let Some(caller) = index.paths.get(&input.caller_file_id)
    {
        if roots_differ(&found) {
            index.keep_own_root(caller, &mut found);
        }
        if roots_differ(&found) {
            return Some(ambiguous(original));
        }
    }
    // The file `ui/Row.ts` before the folder `ui/Row` beside it.
    let files: Vec<&str> = found.iter().filter(|f| !f.1).map(|f| f.2).collect();
    found.retain(|(_, in_folder, root)| !in_folder || !files.contains(root));
    match found.as_slice() {
        [] => None,
        [(one, _, _)] => Some(resolved(one)),
        _ => Some(ambiguous(original)),
    }
}

/// `require('./module').name(..)` and `(await import('./module')).name(..)`.
static LOADED_MODULE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^method_call:(?:require\(|\(\s*await\s+import\()\s*['"`]([^'"`]+)['"`]\s*\)\s*\)?\s*\??\.\s*([\w$]+)"#,
    )
    .unwrap()
});

/// The function of a module that a script loads in the call itself. `None` when
/// the call is another one, or nothing says which file the module is.
pub(crate) fn resolve_loaded(input: &ResolveInput<'_>, evidence: &str) -> Option<ResolveResult> {
    if input.family(input.caller_file_id) != Some(Family::Script) {
        return None;
    }
    let call = LOADED_MODULE.captures(evidence)?;
    let (module, name) = (call.get(1)?.as_str(), call.get(2)?.as_str());
    if name != input.callee_name {
        return None;
    }
    let index = input.imports?.index;
    let source = format!("{module}#{name}");
    let found = resolve_script(input, index, name, &source);
    if found.is_some() || !module.starts_with('.') {
        return found;
    }
    // `module.exports = new Logger()`: a method of that file.
    let file = index.script_files(input.caller_file_id, module);
    let mut methods = input
        .candidates_by_bare_name
        .get(name)
        .map(|all| input.callable(all))
        .unwrap_or_default();
    // `x.name()` is a property of the module function, not that function.
    methods.retain(|c| {
        c.qualified_name.contains('.')
            && file.first() == Some(&c.file_id)
            && !input.is_only_the_module(c)
    });
    Some(match methods.as_slice() {
        [] => unresolved(name),
        [one] => resolved(one),
        _ => ambiguous(name),
    })
}

/// Whether an alias would stand for more than one folder.
fn roots_differ<T>(found: &[(T, bool, &str)]) -> bool {
    found.iter().any(|f| f.2 != found[0].2)
}

/// The function that the JSX tag `<name />` means. A tag names something that the
/// file declares or imports, so a function elsewhere that only shares the name is
/// never the answer: names such as `Link` or `Button` often come from a package.
pub(crate) fn resolve_tag(input: &ResolveInput<'_>) -> ResolveResult {
    let original = input.callee_name;
    let pick = |found: Vec<&ResolveCandidate>| match found.as_slice() {
        [] => unresolved(original),
        [one] => resolved(one),
        _ => ambiguous(original),
    };
    if let Some(reach) = input.reach
        && let Some(result) = super::resolve_own_module(input, original, &reach.around.scope)
    {
        return result;
    }
    let mut own = functions(input, original);
    own.retain(|c| c.file_id == input.caller_file_id);
    if !own.is_empty() {
        return pick(own);
    }
    let (Some(imports), Some(binding)) = (input.imports, input.caller_bindings.get(original))
    else {
        return unresolved(original);
    };
    let source = binding.source_path.as_str();
    if let Some(found) = whole_module(source).and_then(|module| module_itself(input, module)) {
        return found;
    }
    // A default import has no name of its own; the function often shares it.
    let (module, name) = source.split_once('#').unwrap_or((source, original));
    let index = imports.index;
    if module.starts_with('.') {
        let files = index.script_files(input.caller_file_id, module);
        return files
            .get(..1)
            .and_then(|file| pick_in_files(input, index, original, name, file, "index"))
            .unwrap_or_else(|| unresolved(original));
    }
    alias_tail(module)
        .filter(|_| !is_node_module(module))
        .and_then(|tail| resolve_alias(input, index, original, name, module, tail))
        .unwrap_or_else(|| unresolved(original))
}

fn is_node_module(module: &str) -> bool {
    module.starts_with("node:") || NODE_MODULES.contains(&module)
}

/// The path that a specifier of a `tsconfig` alias ends with: `components/Row` of
/// `@/components/Row`, `@components/Row` and `components/Row`. `None` for a
/// specifier of one name, such as `antd`, which is a package. A package with a
/// path, such as `next/link`, reads the same; no file of a project should end so.
fn alias_tail(module: &str) -> Option<&str> {
    let (first, rest) = module.split_once('/')?;
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return None;
    }
    let tail = match first {
        "@" | "~" | "#" | "" => rest,
        _ => module
            .trim_start_matches(['@', '~', '#'])
            .trim_end_matches('/'),
    };
    // TypeScript imports `Row.tsx` as `Row.js`.
    Some(match tail.rsplit_once('.') {
        Some((stem, extension)) if SCRIPT_EXTENSIONS.contains(&extension) => stem,
        _ => tail,
    })
}

/// Jest keeps stand-ins of packages in `__mocks__`, under the package's own path.
fn is_mock(path: &str) -> bool {
    path.split('/').any(|folder| folder == "__mocks__")
}

/// The folder that is left of `path` before `tail`, when the file without its
/// extension ends so, or (`in_folder`) one of its folders does.
fn root_before<'a>(path: &'a str, tail: &str, in_folder: bool) -> Option<&'a str> {
    if in_folder {
        path.match_indices('/')
            .find_map(|(at, _)| folder_before(&path[..at], tail))
    } else {
        folder_before(path.rsplit_once('.')?.0, tail)
    }
}

/// The folder that is left of `path` before `tail`, when `path` ends so.
fn folder_before<'a>(path: &'a str, tail: &str) -> Option<&'a str> {
    let root = path.strip_suffix(tail)?;
    if root.is_empty() {
        Some(root)
    } else {
        root.strip_suffix('/')
    }
}

/// The deepest folder `src` that the file `path` is in.
fn source_folder(path: &str) -> Option<&str> {
    let mut folder = parent(path);
    while !folder.is_empty() {
        if folder == "src" || folder.ends_with("/src") {
            return Some(folder);
        }
        folder = parent(folder);
    }
    None
}

/// Whether the file `path` is in `folder` or deeper; `""` is the repository.
fn holds(folder: &str, path: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The most other places of one name that a call asks.
const MAX_PLACES: usize = 16;

/// A Python name from `source`. When that place has no such function and the
/// file takes the name from others too, as after `except ImportError`, the first
/// of them that has one. `None` when one of them can have it without a sign.
fn resolve_python(
    input: &ResolveInput<'_>,
    imports: Imports<'_>,
    original: &str,
    source: &str,
) -> Option<ResolveResult> {
    let also = input
        .caller_bindings
        .get(&format!("{ALSO_FROM}{original}"))
        .map_or("", |binding| binding.source_path.as_str());
    let others = also
        .lines()
        .filter(|place| *place != source)
        .take(MAX_PLACES);
    // Two functions of the name in one place are an answer too.
    let found_one = |result: &ResolveResult| result.status != ResolutionStatus::Unresolved;
    let mut answer = resolve_python_from(input, imports, original, source);
    for place in others {
        if answer.as_ref().is_some_and(found_one) {
            break;
        }
        let next = resolve_python_from(input, imports, original, place);
        if next.as_ref().is_none_or(found_one) {
            answer = next;
        }
    }
    answer
}

/// `from module import name`, stored as `module.name`.
fn resolve_python_from(
    input: &ResolveInput<'_>,
    imports: Imports<'_>,
    original: &str,
    source: &str,
) -> Option<ResolveResult> {
    let index = imports.index;
    let (module, name) = source.rsplit_once('.')?;
    let mut files = index.python_files(input.caller_file_id, module);
    if files.is_empty() {
        // A module in another source folder, else one from outside (0799). A
        // relative one that is not there is missing.
        files = index
            .python_modules
            .get(module)
            .cloned()
            .unwrap_or_default();
    }
    let found = pick_in_files(input, index, original, name, &files, "__init__");
    // `struct.py` has no `pack` and takes none from the project, so a `pack`
    // elsewhere is another function (0799).
    let none = found.is_none() && !passes_on(input, imports, name, &files);
    found.or_else(|| none.then(|| unresolved(original)))
}

/// Whether one of the Python `files`, which do not define the function `name`,
/// can still have it: from an import or an assignment of the name, a star
/// import, or names made while it runs.
fn passes_on(input: &ResolveInput<'_>, imports: Imports<'_>, name: &str, files: &[i64]) -> bool {
    files.iter().any(|id| {
        let Some(bindings) = imports.bindings.get(id) else {
            return true;
        };
        !bindings.contains_key(FILE_READ)
            || bindings.contains_key(name)
            || bindings.contains_key(OPEN_NAMES)
            || bindings
                .get("*")
                .is_some_and(|stars| imports.index.has_python_module(*id, &stars.source_path))
    }) || functions(input, "__getattr__")
        .iter()
        .any(|c| files.contains(&c.file_id))
}

#[cfg(test)]
#[path = "imports_tests.rs"]
mod tests;
