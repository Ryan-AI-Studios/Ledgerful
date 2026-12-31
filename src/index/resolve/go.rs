//! Where a Go call goes (0863).
//!
//! `package.Function()` follows the import: the `go.mod` files say which folder
//! the path is, and the `package` line of its files says its name. A plain call
//! stays in its folder. A method call follows the written type of its receiver
//! (0877, [`super::go_types`]); where that is not known, it is matched by name.

use super::go_types::{prefer_type_methods, typed_method};
use super::{
    Family, ImportIndex, ResolveCandidate, ResolveInput, ResolveResult, ambiguous, resolved,
    unlinked_call, unresolved,
};
use crate::index::call_graph::{CallEdge, CallKind, go_marks};
use crate::index::languages::go::{default_package_name, top_words};
use std::collections::{HashMap, HashSet};

/// The `go.mod` files and the packages of the project.
#[derive(Debug, Clone, Default)]
pub(super) struct GoProject {
    /// (folder of a `go.mod`, its module path).
    modules: Vec<(String, String)>,
    /// The folders with indexed Go files.
    packages: HashMap<String, Package>,
}

#[derive(Debug, Clone, Default)]
struct Package {
    /// When a file says it.
    name: Option<String>,
    /// Holds every name that a file of the folder declares for its package,
    /// see [`top_words`]; `None` when a file cannot be read.
    words: Option<HashSet<String>>,
}

impl GoProject {
    /// `files` are the indexed Go files, `above` every folder above them.
    pub(super) fn new<'a>(
        files: impl Iterator<Item = (i64, &'a str)>,
        above: HashSet<String>,
        read: &impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut folders: HashMap<String, Vec<&str>> = HashMap::new();
        for (_, path) in files {
            folders
                .entry(folder_of(path).to_string())
                .or_default()
                .push(path);
        }
        let packages = folders
            .into_iter()
            .map(|(folder, mut paths)| {
                paths.sort_unstable();
                // A `main` can be a generator beside the package, and no
                // import gives it.
                let mut name: Option<String> = None;
                let mut words = Some(HashSet::new());
                for path in paths {
                    let Some(text) = read(path) else {
                        words = None;
                        continue;
                    };
                    if let Some(words) = words.as_mut() {
                        top_words(&text, words);
                    }
                    let settled = name.as_deref().is_some_and(|name| name != "main");
                    if !settled && !path.ends_with("_test.go") {
                        name = package_clause(&text).or(name);
                    }
                }
                (folder, Package { name, words })
            })
            .collect();
        let mut modules: Vec<(String, String)> = above
            .into_iter()
            .filter_map(|folder| {
                let file = if folder.is_empty() {
                    "go.mod".to_string()
                } else {
                    format!("{folder}/go.mod")
                };
                let module = module_line(&read(&file)?)?;
                Some((folder, module))
            })
            .collect();
        modules.sort_unstable();
        Self { modules, packages }
    }

    /// The folder of the project that the file `caller` means by the import
    /// `path`; `None` for a package from outside.
    pub(super) fn folder(&self, caller: &str, path: &str) -> Option<String> {
        let matches = self
            .modules
            .iter()
            .filter_map(|(folder, module)| Some((folder, module.len(), below(path, module)?)));
        let longest = matches.clone().map(|found| found.1).max()?;
        let mut best: Vec<(&String, &str)> = matches
            .filter(|found| found.1 == longest)
            .map(|(folder, _, rest)| (folder, rest))
            .collect();
        // Of two modules of one path, that of the calling file.
        if best.len() > 1 {
            let own = self
                .modules
                .iter()
                .filter(|(folder, _)| holds(folder, folder_of(caller)))
                .max_by_key(|(folder, _)| folder.len());
            best.retain(|(folder, _)| own.is_some_and(|own| own.0 == **folder));
        }
        let &[(root, rest)] = best.as_slice() else {
            return None;
        };
        let folder = match (root.as_str(), rest) {
            (root, "") => root.to_string(),
            ("", rest) => rest.to_string(),
            (root, rest) => format!("{root}/{rest}"),
        };
        // A folder below another `go.mod` is not part of this module.
        let other = self
            .modules
            .iter()
            .any(|(inner, _)| inner != root && holds(root, inner) && holds(inner, &folder));
        (!other).then_some(folder)
    }

    /// The name of the package that the import `path` of `caller` brings in
    /// without an alias, and its folder when it is of the project.
    pub(super) fn package<'p>(&'p self, caller: &str, path: &'p str) -> (&'p str, Option<String>) {
        let folder = self
            .folder(caller, path)
            .filter(|folder| self.packages.contains_key(folder));
        let name = folder
            .as_ref()
            .and_then(|folder| self.packages.get(folder)?.name.as_deref());
        (name.unwrap_or_else(|| default_package_name(path)), folder)
    }

    /// Whether `x`, which is no local name in the file `caller` and no import of
    /// it by name, can only be one of `paths` (0865): the folder declares no
    /// `x`, and one of them is from outside, so its package name is not known.
    /// A `.` among them means that this cannot be told.
    pub(super) fn only_outside<'p>(
        &self,
        caller: &str,
        x: &str,
        mut paths: impl Iterator<Item = &'p str> + Clone,
    ) -> bool {
        let declared = self
            .packages
            .get(folder_of(caller))
            .and_then(|package| package.words.as_ref())
            .is_none_or(|words| words.contains(x));
        // `error.Error(err)` names a type that no file declares.
        if declared || x == "error" || paths.clone().any(|path| path == ".") {
            return false;
        }
        // A path of the standard library has no `.` in its first part.
        paths.any(|path| {
            !path.starts_with('=')
                && path
                    .split('/')
                    .next()
                    .is_some_and(|host| host.contains('.'))
                && self.package(caller, path).1.is_none()
        })
    }
}

/// What `path` has after the module path `module`.
fn below<'p>(path: &'p str, module: &str) -> Option<&'p str> {
    let rest = path.strip_prefix(module)?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix('/')
    }
}

pub(super) fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Whether `path` is `folder` or below it.
fn holds(folder: &str, path: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The path of the `module` line of a `go.mod`.
fn module_line(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("module")?;
        let rest = rest.strip_prefix([' ', '\t'])?;
        let path = rest.split("//").next()?.trim().trim_matches(['"', '`']);
        (!path.is_empty()).then(|| path.to_string())
    })
}

/// The name in the `package` clause, which only comments can stand before.
fn package_clause(content: &str) -> Option<String> {
    let mut rest = content.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(comment) = rest.strip_prefix("//") {
            rest = comment.split_once('\n')?.1.trim_start();
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/")?.1.trim_start();
        } else {
            break;
        }
    }
    let name = rest.strip_prefix("package")?;
    let name: String = name
        .strip_prefix([' ', '\t'])?
        .trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// For `removed_callers`: whether the import `path` of the file `caller` can be
/// `x` (`aliased`: it surely is), and then its folder of the project.
pub(crate) fn go_package_folder(
    index: &ImportIndex,
    caller: &str,
    path: &str,
    x: &str,
    aliased: bool,
) -> Option<Option<String>> {
    let project = index.go();
    if aliased {
        return Some(project.folder(caller, path));
    }
    let (name, folder) = project.package(caller, path);
    // A folder that lost its last file still has its path.
    (name == x).then(|| folder.or_else(|| project.folder(caller, path)))
}

/// The target of a Go call; `None` for a call of another language or a value.
/// Without `methods`, a method call is not matched by its name.
pub(crate) fn resolve_go(
    input: &ResolveInput<'_>,
    call: &CallEdge,
    methods: bool,
) -> Option<ResolveResult> {
    if input.family(input.caller_file_id) != Some(Family::Go) || call.call_kind == CallKind::Dynamic
    {
        return None;
    }
    let index = input.imports?.index;
    let caller = index.path_of(input.caller_file_id)?;
    let (evidence, receiver, mark) = go_marks(&call.evidence);
    let mut words = mark
        .unwrap_or_default()
        .split(' ')
        .filter(|word| !word.is_empty());
    let x = words.next().unwrap_or_default();
    let name = input.callee_name.rsplit('.').next().unwrap_or_default();

    if evidence.starts_with("call_expr:") {
        let dots: HashSet<String> = words
            .filter_map(|path| index.go().folder(caller, path))
            .collect();
        return Some(plain(input, index, caller, name, &dots));
    }

    // `x.name` of an import, when only one can be `x`.
    let paths = words.clone();
    let mut found = words.filter_map(|word| match word.strip_prefix('=') {
        Some(path) => Some((path, index.go().package(caller, path).1)),
        None => {
            let (package, folder) = index.go().package(caller, word);
            (package == x).then_some((word, folder))
        }
    });
    let written = format!("{x}.{name}");
    Some(match (found.next(), found.next()) {
        (Some((_, Some(folder))), None) => {
            let targets = functions(input, index, name, |c, path| {
                !c.qualified_name.contains('.')
                    && folder_of(path) == folder
                    && !path.ends_with("_test.go")
            });
            one_of(input, &written, targets)
        }
        // cgo: a C function of the project can be meant.
        (Some(("C", None)), None) if input.may_be_foreign_call() => ambiguous(&written),
        (Some(_), _) => unresolved(&written),
        (None, _) if evidence.starts_with("generic_call:") => unresolved(&written),
        (None, _) => {
            let typed =
                receiver.and_then(|receiver| typed_method(input, index, caller, receiver, name));
            match typed {
                // Outside every function only a link counts.
                Some(found) if methods || found.callee_symbol_id.is_some() => found,
                _ if !methods => unlinked_call(name),
                _ if index.go().only_outside(caller, x, paths) => unresolved(&written),
                _ => method(input, index, caller, name),
            }
        }
    })
}

/// `name()`: a function of the folder, or of a dot import.
fn plain(
    input: &ResolveInput<'_>,
    index: &ImportIndex,
    caller: &str,
    name: &str,
    dots: &HashSet<String>,
) -> ResolveResult {
    let in_test = caller.ends_with("_test.go");
    let exported = name.starts_with(char::is_uppercase);
    let targets = functions(input, index, name, |c, path| {
        let folder = folder_of(path);
        let test = path.ends_with("_test.go");
        !c.qualified_name.contains('.')
            && ((folder == folder_of(caller) && (in_test || !test))
                || (exported && !test && dots.contains(folder)))
    });
    let found = one_of(input, name, targets);
    if found.callee_symbol_id.is_none() && input.may_be_foreign_call() {
        return ambiguous(name);
    }
    found
}

/// `value.name()`: a method, and for a small letter one of the folder.
fn method(
    input: &ResolveInput<'_>,
    index: &ImportIndex,
    caller: &str,
    name: &str,
) -> ResolveResult {
    let in_test = caller.ends_with("_test.go");
    let exported = name.starts_with(char::is_uppercase);
    let mut targets = functions(input, index, name, |c, path| {
        c.qualified_name.contains('.')
            && (exported || folder_of(path) == folder_of(caller))
            && (in_test || !path.ends_with("_test.go"))
    });
    prefer_type_methods(index, &mut targets);
    one_of(input, name, targets)
}

/// The callables `name` that `keep` accepts by the candidate and its file.
fn functions<'a>(
    input: &ResolveInput<'a>,
    index: &ImportIndex,
    name: &str,
    keep: impl Fn(&ResolveCandidate, &str) -> bool,
) -> Vec<&'a ResolveCandidate> {
    let named = input.candidates_by_bare_name.get(name);
    let mut found = input.callable(named.map(Vec::as_slice).unwrap_or_default());
    found.retain(|c| index.path_of(c.file_id).is_some_and(|path| keep(c, path)));
    found
}

/// The only target, or of several the only one of the calling file.
pub(super) fn one_of(
    input: &ResolveInput<'_>,
    written: &str,
    mut targets: Vec<&ResolveCandidate>,
) -> ResolveResult {
    if targets.len() > 1 && targets.iter().any(|c| c.file_id == input.caller_file_id) {
        targets.retain(|c| c.file_id == input.caller_file_id);
    }
    match targets.as_slice() {
        [] => unresolved(written),
        [one] => resolved(one),
        _ => ambiguous(written),
    }
}

#[cfg(test)]
#[path = "go_tests.rs"]
mod tests;
