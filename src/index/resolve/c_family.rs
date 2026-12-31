//! What a C or C++ call can reach (0868): a function with internal linkage of
//! another file is not its target, and of a declaration and a definition the
//! definition is meant.
//!
//! A row without a mark is a definition with external linkage, as every row of
//! an older index.

use super::{Family, ResolveCandidate, ResolveInput, file_family};
use crate::index::std_methods::is_cpp_std_method;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The function is only declared here: there is no body.
pub(crate) const META_C_DECLARATION: &str = "cDeclaration";
/// `static` outside a class, or in an unnamed namespace.
pub(crate) const META_C_INTERNAL: &str = "cInternal";
/// The namespaces and types around the function that its qualified name leaves
/// out, as `ns.Outer`; or [`UNKNOWN_SCOPE`].
pub(crate) const META_C_SCOPE: &str = "cScope";
/// The function is defined outside its class or namespace, as `Widget::value`.
/// More can be around it than is written, after `using namespace ns;`.
pub(crate) const META_C_OUTSIDE: &str = "cOutside";
/// The file has places that the parser cannot read, such as the two branches of
/// an `#if` that open one brace each, and no namespace was found.
pub(crate) const UNKNOWN_SCOPE: &str = "?";

/// `index_metadata` key and value that say the C and C++ rows carry these marks.
pub(crate) const C_FACTS_KEY: &str = "c_facts";
pub(crate) const C_FACTS: &str = "1";

/// The binding with the source files that a file includes, one to a line.
pub(crate) const INCLUDES_BINDING: &str = "#includes";

/// The marks of the indexed C and C++ symbols.
#[derive(Debug, Default)]
pub(super) struct CFacts {
    declarations: HashSet<i64>,
    internal: HashSet<i64>,
    scopes: HashMap<i64, String>,
    outside: HashSet<i64>,
}

impl CFacts {
    pub(super) fn note(&mut self, symbol_id: i64, metadata: &HashMap<String, String>) {
        if metadata.contains_key(META_C_DECLARATION) {
            self.declarations.insert(symbol_id);
        }
        if metadata.contains_key(META_C_INTERNAL) {
            self.internal.insert(symbol_id);
        }
        if let Some(scope) = metadata.get(META_C_SCOPE) {
            self.scopes.insert(symbol_id, scope.clone());
        }
        if metadata.contains_key(META_C_OUTSIDE) {
            self.outside.insert(symbol_id);
        }
    }
}

fn is_header(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["h", "hh", "hpp", "hxx", "h++"]
                .iter()
                .any(|header| extension.eq_ignore_ascii_case(header))
        })
}

/// The qualified name, or the bare one of a function outside any type.
fn own_name(c: &ResolveCandidate) -> &str {
    if c.qualified_name.is_empty() {
        &c.symbol_name
    } else {
        &c.qualified_name
    }
}

/// What a row of a function says of its name.
struct Written<'a> {
    declaration: bool,
    /// See [`META_C_OUTSIDE`].
    outside: bool,
    scope: Option<&'a str>,
    /// See [`own_name`].
    own: &'a str,
}

impl Written<'_> {
    /// The name with every namespace and type around it, without template
    /// arguments: `ns.List.Iterator.next` for `List<T>::Iterator::next`.
    fn full_name(&self) -> String {
        let mut name = String::new();
        if let Some(scope) = self.scope.filter(|scope| *scope != UNKNOWN_SCOPE) {
            name.push_str(scope);
            name.push('.');
        }
        let (around, leaf) = match self.own.rfind('.') {
            Some(dot) => self.own.split_at(dot),
            None => ("", self.own),
        };
        let mut depth = 0usize;
        for c in around.chars() {
            match c {
                '<' => depth += 1,
                '>' => depth = depth.saturating_sub(1),
                _ if depth == 0 => name.push(c),
                _ => {}
            }
        }
        name.push_str(leaf);
        name
    }

    /// Whether more can be around the function than the row says: the scope is
    /// not known, or `Widget::value` is defined after `using namespace ns;`. One
    /// that is defined inside its class says all.
    fn may_lack_scope(&self) -> bool {
        self.scope == Some(UNKNOWN_SCOPE) || self.outside
    }
}

/// The full names of the functions that share a name. A declaration and its
/// definition get the same one. A row that may lack a part takes the name of the
/// one counterpart that it fits, when none has its very name. A function outside
/// any type fits no method.
fn full_names(rows: &[Written<'_>]) -> Vec<String> {
    let names: Vec<String> = rows.iter().map(Written::full_name).collect();
    let of = |declaration: bool| -> HashMap<&str, bool> {
        rows.iter()
            .zip(&names)
            .filter(|(row, _)| row.declaration == declaration)
            .map(|(row, name)| (name.as_str(), row.own.contains('.')))
            .collect()
    };
    let (declared, defined) = (of(true), of(false));
    rows.iter()
        .zip(&names)
        .map(|(row, name)| {
            let others = if row.declaration { &defined } else { &declared };
            if !row.may_lack_scope() || others.contains_key(name.as_str()) {
                return name.clone();
            }
            let qualified = row.own.contains('.');
            let mut fitting = others.iter().filter(|(other, other_qualified)| {
                (qualified || !**other_qualified)
                    && other
                        .strip_suffix(name.as_str())
                        .is_some_and(|around| around.ends_with('.'))
            });
            match (fitting.next(), fitting.next()) {
                (Some((only, _)), None) => (*only).to_string(),
                _ => name.clone(),
            }
        })
        .collect()
}

impl ResolveInput<'_> {
    /// For a caller of the C family: leaves out what has internal linkage in
    /// another file, and then the declarations whose definition remains.
    pub(super) fn retain_c_targets(&self, matches: &mut Vec<&ResolveCandidate>) {
        if self.family(self.caller_file_id) != Some(Family::C) {
            return;
        }
        let Some(reach) = self.reach else {
            return;
        };
        let facts = &reach.facts.c;
        matches.retain(|c| {
            !facts.internal.contains(&c.symbol_id)
                || c.file_id == self.caller_file_id
                || self.shares_internal(c.file_id)
        });
        // `::std::move()` is `std::move()`.
        let owner = reach.owner.map(|o| o.strip_prefix('.').unwrap_or(o));
        // No function of the project.
        if owner.is_some_and(|owner| owner == "std" || owner.starts_with("std.")) {
            matches.clear();
            return;
        }
        let is_declared = |c: &ResolveCandidate| facts.declarations.contains(&c.symbol_id);
        let declared = matches.iter().filter(|c| is_declared(c)).count();
        let owner = owner.filter(|owner| *owner != "this");
        if owner.is_none() && (declared == 0 || declared == matches.len()) {
            return;
        }
        let rows: Vec<Written<'_>> = matches
            .iter()
            .map(|c| Written {
                declaration: is_declared(c),
                outside: facts.outside.contains(&c.symbol_id),
                scope: facts.scopes.get(&c.symbol_id).map(String::as_str),
                own: own_name(c),
            })
            .collect();
        let mut named: Vec<(&ResolveCandidate, String)> =
            matches.iter().copied().zip(full_names(&rows)).collect();
        if let Some(owner) = owner {
            retain_named_owner(owner, &mut named);
        }
        // A declaration of something else, as of a library outside the project,
        // stays: nothing says which of the two is called.
        let defined: HashSet<&str> = named
            .iter()
            .filter(|(c, _)| !is_declared(c))
            .map(|(_, name)| name.as_str())
            .collect();
        *matches = named
            .iter()
            .filter(|(c, name)| !is_declared(c) || !defined.contains(name.as_str()))
            .map(|(c, _)| *c)
            .collect();
    }

    /// Whether the call is `x.size()` in C++, or of another method that the
    /// standard library has as well. The type of `x` is not known, so the name
    /// alone is not enough to link it.
    pub(super) fn is_c_std_method_call(&self) -> bool {
        is_cpp_std_method(self.callee_name) && self.is_c_call_on_unknown_object()
    }

    /// Whether the call is `x.name()` or `x->name()` in C or C++. A method of
    /// the calling file is then no better than one of another file: `insert` of
    /// a class often calls `cache->insert()` of another.
    pub(super) fn is_c_call_on_unknown_object(&self) -> bool {
        self.family(self.caller_file_id) == Some(Family::C)
            && self
                .reach
                .is_some_and(|reach| reach.method && reach.owner.is_none())
    }

    /// Whether the calling file sees the internal functions of `file_id`: it is
    /// a header, or the calling file includes it.
    fn shares_internal(&self, file_id: i64) -> bool {
        let Some(imports) = self.imports else {
            return false;
        };
        let Some(path) = imports.index.path_of(file_id) else {
            return false;
        };
        if is_header(path) {
            return true;
        }
        let Some(included) = self.caller_bindings.get(INCLUDES_BINDING) else {
            return false;
        };
        included.source_path.lines().any(|include| {
            match imports.index.path_target(self.caller_file_id, include) {
                Some(target) => target == file_id,
                // Found through an include folder of the build.
                None => path
                    .strip_suffix(include)
                    .is_some_and(|folder| folder.is_empty() || folder.ends_with('/')),
            }
        })
    }
}

/// `Status::ok()` is the `ok` of `Status` when there is one. Without one,
/// `Status` can be a namespace, an alias or a class that inherits it. `::close()`
/// is outside every namespace and type.
fn retain_named_owner(owner: &str, named: &mut Vec<(&ResolveCandidate, String)>) {
    if owner.is_empty() {
        named.retain(|(_, name)| !name.contains('.'));
        return;
    }
    let class = owner.rsplit('.').next().unwrap_or(owner);
    // All that the call names before only the class: an alias of a namespace is
    // not known.
    for written in [owner, class] {
        let is_of = |(c, name): &(&ResolveCandidate, String)| {
            name.strip_suffix(c.symbol_name.as_str())
                .and_then(|around| around.strip_suffix('.'))
                .and_then(|around| around.strip_suffix(written))
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        };
        if named.iter().any(is_of) {
            named.retain(is_of);
            return;
        }
    }
}

/// A declaration and a definition of the same function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CDefinition {
    pub declaration: i64,
    pub definition: i64,
    /// Something calls or uses the definition, or it is an entry point.
    pub used: bool,
}

/// A stored row of a C or C++ function.
struct StoredFunction {
    id: i64,
    file_id: i64,
    declaration: bool,
    outside: bool,
    /// Internal linkage, in a file that is no header.
    hidden: bool,
    scope: Option<String>,
    own: String,
    used: bool,
}

/// Every pair of a declaration and its definition, for the readers of a stored
/// index. The names agree as in [`full_names`].
pub(crate) fn c_definitions(conn: &Connection) -> Result<Vec<CDefinition>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT s.symbol_name, s.id, s.file_id, f.file_path,
                    instr(IFNULL(s.metadata, ''), '\"{META_C_DECLARATION}\"') > 0,
                    instr(IFNULL(s.metadata, ''), '\"{META_C_INTERNAL}\"') > 0,
                    CASE WHEN instr(IFNULL(s.metadata, ''), '\"{META_C_SCOPE}\"') > 0
                         THEN json_extract(s.metadata, '$.{META_C_SCOPE}') END,
                    IFNULL(NULLIF(s.qualified_name, ''), s.symbol_name),
                    IFNULL(s.entrypoint_kind, '') IN ('ENTRYPOINT', 'HANDLER', 'PUBLIC_API')
                      OR EXISTS (SELECT 1 FROM structural_edges e WHERE e.callee_symbol_id = s.id)
                      OR EXISTS (SELECT 1 FROM file_uses u WHERE u.callee_symbol_id = s.id),
                    instr(IFNULL(s.metadata, ''), '\"{META_C_OUTSIDE}\"') > 0
             FROM project_symbols s
             JOIN project_files f ON f.id = s.file_id
             WHERE s.symbol_kind IN ('Function', 'Method')
               AND s.symbol_name IN (
                   SELECT symbol_name FROM project_symbols
                   WHERE instr(IFNULL(metadata, ''), '\"{META_C_DECLARATION}\"') > 0)
             ORDER BY s.symbol_name, s.id"
        ))
        .into_diagnostic()?;
    let mut rows = stmt.query([]).into_diagnostic()?;
    let mut by_name: BTreeMap<String, Vec<StoredFunction>> = BTreeMap::new();
    while let Some(row) = rows.next().into_diagnostic()? {
        let path: String = row.get(3).into_diagnostic()?;
        if file_family(&path) != Some(Family::C) {
            continue;
        }
        let internal: bool = row.get(5).into_diagnostic()?;
        let function = StoredFunction {
            id: row.get(1).into_diagnostic()?,
            file_id: row.get(2).into_diagnostic()?,
            declaration: row.get(4).into_diagnostic()?,
            hidden: internal && !is_header(&path),
            scope: row.get(6).into_diagnostic()?,
            own: row.get(7).into_diagnostic()?,
            used: row.get(8).into_diagnostic()?,
            outside: row.get(9).into_diagnostic()?,
        };
        by_name
            .entry(row.get(0).into_diagnostic()?)
            .or_default()
            .push(function);
    }
    let mut found = Vec::new();
    for functions in by_name.values() {
        let written: Vec<Written<'_>> = functions
            .iter()
            .map(|function| Written {
                declaration: function.declaration,
                outside: function.outside,
                scope: function.scope.as_deref(),
                own: &function.own,
            })
            .collect();
        let names = full_names(&written);
        let mut defined: HashMap<&str, Vec<&StoredFunction>> = HashMap::new();
        for (function, name) in functions.iter().zip(&names) {
            if !function.declaration {
                defined.entry(name).or_default().push(function);
            }
        }
        for (declaration, name) in functions.iter().zip(&names) {
            if !declaration.declaration {
                continue;
            }
            for definition in defined.get(name.as_str()).into_iter().flatten() {
                if definition.hidden && definition.file_id != declaration.file_id {
                    continue;
                }
                found.push(CDefinition {
                    declaration: declaration.id,
                    definition: definition.id,
                    used: definition.used,
                });
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
#[path = "c_family_tests.rs"]
mod tests;
