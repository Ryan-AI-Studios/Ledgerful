//! A `use` of one inline module names a function of another of the same file
//! (0800), as a test module does with the helpers of a second one.
//!
//! Such a file has rows that say where each `use` and each function stands (see
//! `languages::rust::use_places`). Only the `use` of the module that the call is
//! in counts.

use super::{ResolveCandidate, ResolveInput, ResolveResult};
use super::{ambiguous, imports, resolved, unresolved};
use crate::index::bindings::BindingInfo;
use crate::index::call_facts::{DECLARED_IN, GLOBS_IN, INLINE_MODULES, USED_IN};
use std::collections::{HashMap, HashSet};

/// A `use` of a name, or a glob.
#[derive(Debug, Clone, Copy)]
struct Used<'a> {
    module: &'a str,
    /// The function whose body holds it, or an empty text.
    function: &'a str,
    public: bool,
    path: &'a str,
}

/// A function `name`: where it is declared.
#[derive(Debug, Clone, Copy)]
struct Declared<'a> {
    module: &'a str,
    /// The function whose body holds it, or an empty text.
    function: &'a str,
    public: bool,
}

/// What the paths of the `use` in sight lead to.
struct Search<'s, 'a> {
    input: &'s ResolveInput<'a>,
    /// The inline modules of the calling file.
    modules: HashSet<&'a str>,
    /// Module, name and whether what is private there was in sight, so that
    /// globs that lead to one another end.
    seen: HashSet<(String, String, bool)>,
    /// Functions of the calling file.
    here: Vec<&'a ResolveCandidate>,
    elsewhere: Vec<&'a ResolveCandidate>,
    /// A path leaves the file, and what it brings in cannot be told here.
    open: bool,
}

/// The answer for the plain call, or the value, `name` of a file with such rows.
/// `None` leaves it to the other rules.
pub(super) fn resolve_inline<'a>(input: &ResolveInput<'a>, name: &str) -> Option<ResolveResult> {
    let around = input.reach?.around;
    let modules = &input.caller_bindings.get(INLINE_MODULES)?.source_path;
    // The functions around the call, without the modules before them.
    let functions = around.scope.strip_prefix(around.modules.as_str());
    let functions = functions.unwrap_or(&around.scope);
    // In the module of the call, or in a function around it.
    let in_sight = |module: &str, function: &str| {
        module == around.modules
            && (function.is_empty() || functions.split("::").any(|part| part == function))
    };

    // A function of the module itself goes before any import.
    let declared = declared(input, name);
    if declared
        .iter()
        .any(|own| in_sight(own.module, own.function))
    {
        return None;
    }

    let named = uses(input, name);
    let globs = uses(input, "*");
    let elsewhere = !declared.is_empty() || !named.is_empty() || !globs.is_empty();
    let sighted = |used: &[Used<'a>]| -> Vec<Used<'a>> {
        used.iter()
            .copied()
            .filter(|used| in_sight(used.module, used.function))
            .collect()
    };
    let (named, globs) = (sighted(&named), sighted(&globs));

    let mut search = Search {
        input,
        modules: modules.lines().collect(),
        seen: HashSet::new(),
        here: Vec::new(),
        elsewhere: Vec::new(),
        open: false,
    };
    // A name that is taken goes before the globs.
    let mut chosen = if named.is_empty() {
        globs.clone()
    } else {
        named.clone()
    };
    // And the `use` of a function body before that of its module.
    if !named.is_empty() && chosen.iter().any(|used| !used.function.is_empty()) {
        chosen.retain(|used| !used.function.is_empty());
    }
    for used in &chosen {
        search.follow(used, name, &around.modules);
    }

    if !search.here.is_empty() {
        let mut found = search.here;
        found.extend(search.elsewhere);
        found.sort_by_key(|c| c.symbol_id);
        found.dedup_by_key(|c| c.symbol_id);
        return Some(match found.as_slice() {
            [one] => resolved(one),
            _ => ambiguous(name),
        });
    }
    if !named.is_empty() {
        let mut found = search.elsewhere;
        found.sort_by_key(|c| c.symbol_id);
        found.dedup_by_key(|c| c.symbol_id);
        // Another `use` that names no function here is for the other rules.
        return match found.as_slice() {
            [one] => Some(resolved(one)),
            _ => None,
        };
    }
    // So is a glob that leads out of the file, also by way of another module.
    if search.open || !search.elsewhere.is_empty() {
        return None;
    }
    // Nothing in sight gives the name, and a `use` of another module never does.
    elsewhere.then(|| unresolved(name))
}

impl<'a> Search<'_, 'a> {
    /// Add what `used`, a taken name or a glob, gives for `name` to the module
    /// `user`.
    fn follow(&mut self, used: &Used<'a>, name: &str, user: &str) {
        let glob = used.path.strip_suffix("::*");
        let (prefix, taken) = match glob {
            Some(prefix) => (prefix, name),
            None => match used.path.rsplit_once("::") {
                Some((prefix, last)) if last != "self" => (prefix, last),
                _ => {
                    self.open = true;
                    return;
                }
            },
        };
        if let Some(module) = self.module_here(prefix, used.module) {
            self.offers(module, taken, user);
            return;
        }
        // A glob names no function itself, so `taken` is asked of its module.
        let prefix = self.path_in_file(prefix, used.module);
        let found = imports::used_functions(self.input, &format!("{prefix}::{taken}"));
        self.open |= glob.is_none() || self.input.can_bring_in(&format!("{prefix}::*"));
        self.elsewhere.extend(found);
    }

    /// Add what the module `module` of the calling file has under `name` for the
    /// module `user`: its own function, else what it takes, else its globs.
    fn offers(&mut self, module: String, name: &str, user: &str) {
        // What is private is for its module and the modules inside it.
        let inside = holds(&module, user);
        let step = (module.clone(), name.to_string(), inside);
        if !self.seen.insert(step) {
            return;
        }
        let mut own = declared(self.input, name);
        own.retain(|own| own.module == module && own.function.is_empty());
        if !own.is_empty() {
            // One that `user` may not see still goes before the globs.
            if inside || own.iter().any(|own| own.public) {
                self.here.extend(rows(self.input, &module, name));
            }
            return;
        }
        let of_module = |name: &str| {
            let mut used = uses(self.input, name);
            used.retain(|used| used.module == module && used.function.is_empty());
            used
        };
        let mut next = of_module(name);
        if next.is_empty() {
            next = of_module("*");
        }
        next.retain(|used| used.public || inside);
        for used in next {
            self.follow(&used, name, &module);
        }
    }

    /// The module of the calling file that `prefix`, written in `from`, names;
    /// empty for the file itself.
    fn module_here(&self, prefix: &str, from: &str) -> Option<String> {
        let first = prefix.split("::").next()?;
        let found = if first == "crate" {
            let rest = prefix.strip_prefix(self.own_module()?)?;
            match rest.strip_prefix("::") {
                Some(module) => module.to_string(),
                None if rest.is_empty() => String::new(),
                None => return None,
            }
        } else {
            let mut parts = segments(from);
            // `use util::help` names a child of the module it stands in.
            if !matches!(first, "self" | "super") {
                let mut child = parts.clone();
                child.push(first);
                if !self.modules.contains(child.join("::").as_str()) {
                    return None;
                }
            }
            walk(&mut parts, prefix)?;
            parts.join("::")
        };
        (found.is_empty() || self.modules.contains(found.as_str())).then_some(found)
    }

    /// `prefix`, written in `from`, as the file itself would write it.
    fn path_in_file(&self, prefix: &str, from: &str) -> String {
        let relative = matches!(prefix.split("::").next(), Some("self" | "super"));
        let Some(own) = self.own_module().filter(|_| relative) else {
            return prefix.to_string();
        };
        let mut parts = segments(own);
        parts.extend(segments(from));
        match walk(&mut parts, prefix) {
            Some(()) => parts.join("::"),
            None => prefix.to_string(),
        }
    }

    fn own_module(&self) -> Option<&'a str> {
        let index = self.input.imports?.index;
        index.own_module(self.input.caller_file_id)
    }
}

/// The globs of the calling file that the call sees, see [`in_sight`]. A file
/// without such rows has them only at its top.
pub(super) fn globs_in_sight<'a>(input: &ResolveInput<'a>) -> Vec<Vec<&'a str>> {
    if input.reach.is_some() && input.caller_bindings.contains_key(GLOBS_IN) {
        return in_sight(input, "*");
    }
    let row = input.caller_bindings.get("*");
    let globs = row.into_iter().flat_map(|row| row.source_path.lines());
    vec![globs.collect()]
}

/// The paths of the `use` of `name`, or of `*`, that the call sees, the nearest
/// first: those of each function around it, those of its module, and with `use
/// super::*` there those of the module above.
pub(super) fn in_sight<'a>(input: &ResolveInput<'a>, name: &str) -> Vec<Vec<&'a str>> {
    let used = used_in(input.caller_bindings, name);
    let Some(reach) = input.reach.filter(|_| !used.is_empty()) else {
        return Vec::new();
    };
    let of = |used: &[Used<'a>], module: &str, function: &str| -> Vec<&'a str> {
        used.iter()
            .filter(|used| used.module == module && used.function == function)
            .map(|used| used.path)
            .collect()
    };
    let around = reach.around;
    let mut module = around.modules.as_str();
    let functions = around.scope.strip_prefix(module);
    let functions = functions.unwrap_or(&around.scope).rsplit("::");
    let mut levels: Vec<Vec<&'a str>> = functions
        .filter(|function| !function.is_empty())
        .map(|function| of(&used, module, function))
        .collect();
    let globs = used_in(input.caller_bindings, "*");
    loop {
        levels.push(of(&used, module, ""));
        if module.is_empty() || !of(&globs, module, "").contains(&"super::*") {
            return levels;
        }
        module = module.rsplit_once("::").map_or("", |(above, _)| above);
    }
}

/// What the `use` of the module `inner` of a file, `""` for the file itself, take
/// for `name`, or their globs for `*`: the paths as the file would write them. A
/// path to a module of the file starts with `own`, the module that the file is.
/// The `use` of a function body is for that function alone.
pub(super) fn paths_of(
    bindings: &imports::FileBindings,
    file_id: i64,
    own: &str,
    inner: &str,
    name: &str,
) -> Vec<String> {
    let Some(rows) = bindings.get(&file_id) else {
        return Vec::new();
    };
    let modules: HashSet<&str> = rows
        .get(INLINE_MODULES)
        .into_iter()
        .flat_map(|row| row.source_path.lines())
        .collect();
    used_in(rows, name)
        .into_iter()
        .filter(|used| used.module == inner && used.function.is_empty())
        .map(|used| {
            let first = used.path.split("::").next().unwrap_or("");
            let mut child = segments(inner);
            child.push(first);
            let relative = matches!(first, "self" | "super");
            let mut parts = segments(own);
            parts.extend(segments(inner));
            let here = relative || modules.contains(child.join("::").as_str());
            match walk(&mut parts, used.path).filter(|()| here) {
                Some(()) => parts.join("::"),
                None => used.path.to_string(),
            }
        })
        .collect()
}

fn segments(module: &str) -> Vec<&str> {
    module.split("::").filter(|part| !part.is_empty()).collect()
}

/// Read `path` from the module `parts`; `None` when a `super` leads out of it.
fn walk<'p>(parts: &mut Vec<&'p str>, path: &'p str) -> Option<()> {
    for part in path.split("::") {
        match part {
            "self" => {}
            "super" => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(())
}

/// Whether the module `inner` is `module` or inside it.
fn holds(module: &str, inner: &str) -> bool {
    module.is_empty()
        || inner
            .strip_prefix(module)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

/// Where the calling file declares a function `name`.
fn declared<'a>(input: &ResolveInput<'a>, name: &str) -> Vec<Declared<'a>> {
    input
        .caller_bindings
        .get(&format!("{DECLARED_IN}{name}"))
        .into_iter()
        .flat_map(|row| row.source_path.lines())
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            Some(Declared {
                module: fields.next()?,
                function: fields.next()?,
                public: fields.next()? == "pub",
            })
        })
        .collect()
}

/// The `use` of the calling file that bind `name`, or its globs for `*`.
fn uses<'a>(input: &ResolveInput<'a>, name: &str) -> Vec<Used<'a>> {
    used_in(input.caller_bindings, name)
}

fn used_in<'a>(rows: &'a HashMap<String, BindingInfo>, name: &str) -> Vec<Used<'a>> {
    rows.get(&format!("{USED_IN}{name}"))
        .into_iter()
        .flat_map(|row| row.source_path.lines())
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            Some(Used {
                module: fields.next()?,
                function: fields.next()?,
                public: fields.next()? == "pub",
                path: fields.next()?,
            })
        })
        .collect()
}

/// The row of the function `name` of `module`: the one with the module in its
/// name, else the one that all of this name outside the tests share.
fn rows<'a>(input: &ResolveInput<'a>, module: &str, name: &str) -> Vec<&'a ResolveCandidate> {
    let mut here: Vec<&ResolveCandidate> = input
        .candidates_by_bare_name
        .get(name)
        .into_iter()
        .flatten()
        .filter(|c| {
            c.file_id == input.caller_file_id
                && c.symbol_kind == "Function"
                && input
                    .reach
                    .is_none_or(|reach| reach.allows(c, input.caller_file_id))
        })
        .collect();
    // Modules for several builds share a row, which has the name of one.
    let stands_in = |c: &ResolveCandidate| {
        let facts = input.reach.map(|reach| reach.facts);
        !module.is_empty()
            && !c.qualified_name.contains('.')
            && facts.is_some_and(|facts| facts.inline_modules(c.symbol_id).any(|own| own == module))
    };
    if here.iter().any(|c| stands_in(c)) {
        here.retain(|c| stands_in(c));
        return here;
    }
    let own = format!("{module}::{name}");
    if here.iter().any(|c| c.qualified_name == own) {
        here.retain(|c| c.qualified_name == own);
    } else {
        here.retain(|c| !c.qualified_name.contains("::") && !c.qualified_name.contains('.'));
    }
    here
}

#[cfg(test)]
#[path = "inline_tests.rs"]
mod tests;
