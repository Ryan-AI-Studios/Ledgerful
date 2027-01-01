//! What a Rust call can reach (0762): a function that is not visible from the
//! caller, or that takes another number of arguments, is not its target.
//!
//! Only proven facts count. A symbol without a fact, or a file whose place in
//! the module tree is not proven, leaves the candidate in.

use super::c_family::CFacts;
use super::{
    ImportIndex, META_C_DECLARATION, META_C_INTERNAL, META_C_OUTSIDE, META_C_SCOPE, Made,
    ModuleRef, ResolveCandidate,
};
use crate::index::call_graph::{CallEdge, CallKind};
use crate::index::symbols::META_IN_TESTS;
use std::collections::{HashMap, HashSet};

/// `private`, `super`, `crate` or `in crate::a::b`. Public functions and trait
/// methods have none.
pub(crate) const META_CALL_SCOPE: &str = "callScope";
/// `2`, or `self,2` for a method with two parameters beside `self`.
pub(crate) const META_CALL_PARAMS: &str = "callParams";
/// On `mod name;`, one line for each way it can be loaded: empty for the usual
/// files, a `#[path]` value, or `?file.rs` when only the end of the path is known.
/// Two empty lines: the usual files, with more than one declaration of the name.
pub(crate) const META_MOD_FILE: &str = "modFile";

/// The inline modules around a function or method, `a::b` (0806). A row that
/// functions of several modules share has a line for each, empty for the file
/// itself. Without it, the function stands in none.
pub(crate) const META_CALL_MODULE: &str = "callModule";

/// `index_metadata` key and value that say the Rust rows carry these facts.
pub(crate) const RUST_FACTS_KEY: &str = "rust_call_facts";
pub(crate) const RUST_FACTS: &str = "7";

#[derive(Debug, Default)]
struct Declared {
    scope: Option<String>,
    /// Parameters beside `self`, and whether there is a `self`.
    params: Option<(usize, bool)>,
    /// See [`META_CALL_MODULE`].
    modules: Option<String>,
    /// It exists only in test builds.
    test: bool,
}

/// The facts of the indexed Rust symbols and the module tree of their files.
#[derive(Debug, Default)]
pub struct RustFacts {
    symbols: HashMap<i64, Declared>,
    /// file_id → the files that declare it with `mod`.
    parents: HashMap<i64, Vec<i64>>,
    /// file_id → itself and every file above it, for the files whose whole way
    /// up to a crate root is known.
    above: HashMap<i64, HashSet<i64>>,
    roots: HashSet<i64>,
    modules: HashMap<i64, String>,
    /// The marks of C and C++ (0868), which every loader of these facts reads
    /// along.
    pub(super) c: CFacts,
}

/// What stands around a place in a file.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Around {
    /// The inline modules, `a::tests`.
    pub modules: String,
    /// The modules and functions, and the type of a method: `tests::S::run`.
    pub scope: String,
}

/// The facts that apply to one call.
#[derive(Debug, Clone, Copy)]
pub struct Reach<'a> {
    pub facts: &'a RustFacts,
    /// The number of arguments as written; `None` when it is not known.
    pub args: Option<usize>,
    /// Written `receiver.name(..)`, so `self` is not among the arguments.
    pub method: bool,
    /// What a C++ call names before the function, `Status` for
    /// `Status::ok()`, or `this` (0868). Read only for the C family.
    pub owner: Option<&'a str>,
    /// What is around the call. Empty when no name of the file needs it.
    pub around: &'a Around,
    /// The name of the call, when no function of that name in the calling
    /// file can be seen from it (0801).
    pub unseen: Option<&'a str>,
    /// The modules that the receiver of `receiver.name` can be (0803). Empty
    /// when it is none.
    pub receiver: &'a [ModuleRef],
    /// The imports that a plain name of a script can be where it stands (0817).
    pub given: &'a [ModuleRef],
    /// The imports that the class of a construction can be, see
    /// `resolve_constructor` (0822).
    pub class_from: &'a [ModuleRef],
    /// What the name of the receiver surely is not (0818).
    pub hidden: Hidden,
    /// The object that the method is called on, when its class is named (0845).
    pub made: Option<&'a Made>,
    /// What `X` of `X.name()` in a script can be when it is an object that a
    /// module holds (0911). Python has this in `made`.
    pub object: Option<&'a Made>,
}

/// What the name `X` of `X.name()` or `new X().name()` in a script surely is
/// not where the call stands, by the scopes of the file, and whether some module
/// gives it (0818).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hidden {
    /// Not the `X` that the file imports: a parameter or a local has the name.
    pub import: bool,
    /// Not a class `X` of the file: a parameter, a local or an import has it.
    pub class: bool,
    /// A module gives it, in a form that is not followed, as `require('./x') || {}`.
    pub loaded: bool,
    /// Not a "not": it surely is the function or class that the file declares.
    /// Read only for an `X.name` that the file has a row of (0846).
    pub declared: bool,
}

impl<'a> Reach<'a> {
    pub fn of(facts: &'a RustFacts, call: &'a CallEdge, around: &'a Around) -> Self {
        Self {
            facts,
            args: call.args,
            method: call.call_kind == CallKind::MethodCall,
            owner: call.self_type.as_deref(),
            around,
            unseen: None,
            receiver: &[],
            given: &[],
            class_from: &[],
            hidden: Hidden::default(),
            made: None,
            object: None,
        }
    }

    /// Whether `c` is a function of the calling file that the call cannot see.
    pub(super) fn hides(&self, c: &ResolveCandidate, caller_file_id: i64) -> bool {
        self.unseen == Some(c.symbol_name.as_str())
            && c.file_id == caller_file_id
            && c.symbol_kind == "Function"
            && !c.qualified_name.contains('.')
    }

    pub(super) fn allows(&self, c: &ResolveCandidate, caller_file_id: i64) -> bool {
        if self.hides(c, caller_file_id) {
            return false;
        }
        let Some(declared) = self.facts.symbols.get(&c.symbol_id) else {
            return true;
        };
        if let (Some(args), Some((params, has_self))) = (self.args, declared.params) {
            let fits = if self.method {
                has_self && args == params
            } else {
                args == params + usize::from(has_self)
            };
            if !fits {
                return false;
            }
        }
        match &declared.scope {
            Some(scope) => self.facts.visible(scope, c.file_id, caller_file_id),
            None => true,
        }
    }
}

impl RustFacts {
    /// The inline modules that the function `symbol_id` stands in, one for each
    /// of those that share its row; empty for the file itself.
    pub(super) fn inline_modules(&self, symbol_id: i64) -> impl Iterator<Item = &str> {
        let modules = self
            .symbols
            .get(&symbol_id)
            .and_then(|declared| declared.modules.as_deref());
        modules.unwrap_or("").split('\n')
    }

    /// Whether the function stands only in inline modules that are not for tests.
    pub(super) fn only_in_modules(&self, symbol_id: i64) -> bool {
        !self.symbols.get(&symbol_id).is_some_and(|own| own.test)
            && self.inline_modules(symbol_id).all(|own| !own.is_empty())
    }

    /// `symbols` are `(symbol_id, file_id, symbol_name, metadata)` of all
    /// indexed symbols.
    pub fn new<'a>(
        index: &ImportIndex,
        symbols: impl IntoIterator<Item = (i64, i64, &'a str, Option<&'a str>)>,
    ) -> Self {
        let mut facts = Self::default();
        let mut mods: Vec<(i64, &str, String)> = Vec::new();
        for (symbol_id, file_id, name, metadata) in symbols {
            let Some(metadata) = metadata.filter(|m| {
                [
                    META_CALL_SCOPE,
                    META_CALL_PARAMS,
                    META_CALL_MODULE,
                    META_MOD_FILE,
                    META_C_DECLARATION,
                    META_C_INTERNAL,
                    META_C_SCOPE,
                    META_C_OUTSIDE,
                ]
                .iter()
                .any(|key| m.contains(key))
            }) else {
                continue;
            };
            let Ok(metadata) = serde_json::from_str::<HashMap<String, String>>(metadata) else {
                continue;
            };
            facts.c.note(symbol_id, &metadata);
            if let Some(ways) = metadata.get(META_MOD_FILE) {
                mods.push((file_id, name, ways.clone()));
            }
            let declared = Declared {
                scope: metadata.get(META_CALL_SCOPE).cloned(),
                params: metadata.get(META_CALL_PARAMS).and_then(|p| parse_params(p)),
                modules: metadata.get(META_CALL_MODULE).cloned(),
                test: metadata.contains_key(META_IN_TESTS),
            };
            if declared.scope.is_some() || declared.params.is_some() || declared.modules.is_some() {
                facts.symbols.insert(symbol_id, declared);
            }
        }
        facts.build_tree(index, &mods);
        facts
    }

    /// `mods` are `(declaring file, name, ways)`.
    fn build_tree(&mut self, index: &ImportIndex, mods: &[(i64, &str, String)]) {
        let mut path_targets: HashSet<i64> = HashSet::new();
        let mut unsure_ends: HashSet<&str> = HashSet::new();
        for (parent, _, ways) in mods {
            for way in ways.split('\n').filter(|way| !way.is_empty()) {
                if let Some(end) = way.strip_prefix('?') {
                    unsure_ends.insert(end);
                } else if let Some(child) = index.path_target(*parent, way) {
                    path_targets.insert(child);
                    self.parents.entry(child).or_default().push(*parent);
                }
            }
        }
        for (parent, name, ways) in mods {
            if !ways.split('\n').any(str::is_empty) {
                continue;
            }
            let loaded_by_path = path_targets.contains(parent);
            for child in index.module_files(*parent, name, loaded_by_path) {
                self.parents.entry(child).or_default().push(*parent);
            }
        }

        for (file_id, path) in index.rust_files() {
            if index.is_crate_root(file_id) {
                self.roots.insert(file_id);
            }
            if let Some(module) = index.module_of(file_id) {
                self.modules.insert(file_id, module.to_string());
            }
            let unsure = unsure_ends.iter().any(|end| {
                path.strip_suffix(end)
                    .is_some_and(|folder| folder.is_empty() || folder.ends_with('/'))
            });
            if unsure {
                self.parents.remove(&file_id);
                self.roots.remove(&file_id);
            }
        }
        let files: Vec<i64> = index.rust_files().map(|(id, _)| id).collect();
        for file_id in files {
            if let Some(above) = self.walk_up(file_id) {
                self.above.insert(file_id, above);
            }
        }
    }

    /// `None` when a file on the way up is neither declared nor a crate root.
    fn walk_up(&self, file_id: i64) -> Option<HashSet<i64>> {
        let mut seen = HashSet::from([file_id]);
        let mut open = vec![file_id];
        while let Some(file) = open.pop() {
            match self.parents.get(&file) {
                Some(parents) => {
                    for parent in parents {
                        if seen.insert(*parent) {
                            open.push(*parent);
                        }
                    }
                }
                None if self.roots.contains(&file) => {}
                None => return None,
            }
        }
        Some(seen)
    }

    /// Whether `scope`, declared in `callee`, can be seen from `caller`.
    fn visible(&self, scope: &str, callee: i64, caller: i64) -> bool {
        if callee == caller {
            return true;
        }
        let (Some(from), Some(to)) = (self.above.get(&caller), self.above.get(&callee)) else {
            return true;
        };
        match scope {
            "private" => from.contains(&callee),
            "super" => self
                .parents
                .get(&callee)
                .is_none_or(|parents| parents.iter().any(|p| from.contains(p))),
            "crate" => to
                .iter()
                .any(|file| self.roots.contains(file) && from.contains(file)),
            _ => {
                let Some(path) = scope.strip_prefix("in ") else {
                    return true;
                };
                let mut named = to
                    .iter()
                    .filter(|file| self.modules.get(*file).is_some_and(|m| m == path))
                    .peekable();
                // An inline module of that name has no file.
                named.peek().is_none() || named.any(|file| from.contains(file))
            }
        }
    }
}

fn parse_params(text: &str) -> Option<(usize, bool)> {
    match text.strip_prefix("self,") {
        Some(count) => Some((count.parse().ok()?, true)),
        None => Some((text.parse().ok()?, false)),
    }
}

#[cfg(test)]
#[path = "reach_tests.rs"]
mod tests;
