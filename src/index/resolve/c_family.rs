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
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// The function is only declared here: there is no body.
pub(crate) const META_C_DECLARATION: &str = "cDeclaration";
/// `static` outside a class, or in an unnamed namespace.
pub(crate) const META_C_INTERNAL: &str = "cInternal";
/// The namespaces and types around the function that its qualified name leaves
/// out, as `ns.Outer`.
pub(crate) const META_C_SCOPE: &str = "cScope";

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
    }

    fn full_name<'a>(&self, c: &'a ResolveCandidate) -> Cow<'a, str> {
        let scope = self.scopes.get(&c.symbol_id).map(String::as_str);
        full_name(scope, own_name(c))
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

/// The name with every namespace and type around it: `ns.Widget.value`.
fn full_name<'a>(scope: Option<&str>, own: &'a str) -> Cow<'a, str> {
    match scope {
        Some(scope) => Cow::Owned(format!("{scope}.{own}")),
        None => Cow::Borrowed(own),
    }
}

/// Whether a definition that is written as `Widget::value`, with the full name
/// `defined`, can be that of the declaration `declared` in a namespace: after
/// `using namespace ns;` it is the one of `ns.Widget.value`. Only for a
/// definition without a declaration of its very name.
fn defines_after_using(declared: &str, defined: &str) -> bool {
    declared
        .strip_suffix(defined)
        .is_some_and(|around| around.ends_with('.'))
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
        self.retain_named_owner(facts, reach.owner, matches);
        let is_declared = |c: &&ResolveCandidate| facts.declarations.contains(&c.symbol_id);
        if !matches.iter().any(is_declared) || matches.iter().all(is_declared) {
            return;
        }
        let declared: HashSet<Cow<'_, str>> = matches
            .iter()
            .filter(|c| is_declared(c))
            .map(|c| facts.full_name(c))
            .collect();
        let mut defined = HashSet::new();
        let mut after_using = Vec::new();
        for c in matches.iter().filter(|c| !is_declared(c)) {
            let name = facts.full_name(c);
            if !declared.contains(&name) && own_name(c).contains('.') {
                after_using.push(name);
            } else {
                defined.insert(name);
            }
        }
        // A declaration of something else, as of a library outside the project,
        // stays: nothing says which of the two is called.
        matches.retain(|c| {
            if !is_declared(c) {
                return true;
            }
            let name = facts.full_name(c);
            !defined.contains(&name)
                && !after_using
                    .iter()
                    .any(|definition| defines_after_using(&name, definition))
        });
    }

    /// `std::move()` is no function of the project, and `Status::ok()` is the
    /// `ok` of `Status` when there is one. Without one, `Status` can be a
    /// namespace, an alias or a class that inherits it. `::close()` is outside
    /// every namespace and type.
    fn retain_named_owner(
        &self,
        facts: &CFacts,
        owner: Option<&str>,
        matches: &mut Vec<&ResolveCandidate>,
    ) {
        let Some(owner) = owner else {
            return;
        };
        if owner.is_empty() {
            matches.retain(|c| !facts.full_name(c).contains('.'));
            return;
        }
        // `::std::move()` is `std::move()`.
        let owner = owner.strip_prefix('.').unwrap_or(owner);
        if owner == "std" || owner.starts_with("std.") {
            matches.clear();
            return;
        }
        let class = owner.rsplit('.').next().unwrap_or(owner);
        if class.is_empty() || class == "this" {
            return;
        }
        let is_named = |c: &&ResolveCandidate| {
            let name = facts.full_name(c);
            name.strip_suffix(c.symbol_name.as_str())
                .and_then(|around| around.strip_suffix('.'))
                .is_some_and(|around| around.rsplit('.').next() == Some(class))
        };
        if matches.iter().any(is_named) {
            matches.retain(is_named);
        }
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

/// A declaration and a definition of the same function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CDefinition {
    pub declaration: i64,
    pub definition: i64,
    /// Something calls or uses the definition, or it is an entry point.
    pub used: bool,
}

/// Every pair of a declaration and its definition, for the readers of a stored
/// index. The names agree as in [`ResolveInput::retain_c_targets`].
pub(crate) fn c_definitions(conn: &Connection) -> Result<Vec<CDefinition>> {
    let scope = |row: &str| {
        format!(
            "CASE WHEN instr(IFNULL({row}.metadata, ''), '\"{META_C_SCOPE}\"') > 0
                  THEN json_extract({row}.metadata, '$.{META_C_SCOPE}') END"
        )
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT d.id, x.id, IFNULL(NULLIF(d.qualified_name, ''), d.symbol_name),
                    IFNULL(NULLIF(x.qualified_name, ''), x.symbol_name),
                    d.file_id, x.file_id, df.file_path, xf.file_path,
                    instr(IFNULL(x.metadata, ''), '\"{META_C_INTERNAL}\"') > 0,
                    IFNULL(x.entrypoint_kind, '') IN ('ENTRYPOINT', 'HANDLER', 'PUBLIC_API')
                      OR EXISTS (SELECT 1 FROM structural_edges e WHERE e.callee_symbol_id = x.id)
                      OR EXISTS (SELECT 1 FROM file_uses u WHERE u.callee_symbol_id = x.id),
                    {}, {}
             FROM project_symbols d
             JOIN project_files df ON df.id = d.file_id
             JOIN project_symbols x ON x.symbol_name = d.symbol_name
             JOIN project_files xf ON xf.id = x.file_id
             WHERE instr(IFNULL(d.metadata, ''), '\"{META_C_DECLARATION}\"') > 0
               AND instr(IFNULL(x.metadata, ''), '\"{META_C_DECLARATION}\"') = 0
               AND x.symbol_kind IN ('Function', 'Method')",
            scope("d"),
            scope("x"),
        ))
        .into_diagnostic()?;
    let mut rows = stmt.query([]).into_diagnostic()?;
    let mut found = Vec::new();
    let mut after_using = Vec::new();
    let mut declared_itself: HashSet<i64> = HashSet::new();
    while let Some(row) = rows.next().into_diagnostic()? {
        let own_declared: String = row.get(2).into_diagnostic()?;
        let own_defined: String = row.get(3).into_diagnostic()?;
        let declared_scope: Option<String> = row.get(10).into_diagnostic()?;
        let defined_scope: Option<String> = row.get(11).into_diagnostic()?;
        let declared = full_name(declared_scope.as_deref(), &own_declared);
        let defined = full_name(defined_scope.as_deref(), &own_defined);
        let same_name = declared == defined;
        if !same_name && !(own_defined.contains('.') && defines_after_using(&declared, &defined)) {
            continue;
        }
        let same_file =
            row.get::<_, i64>(4).into_diagnostic()? == row.get::<_, i64>(5).into_diagnostic()?;
        let declared_in: String = row.get(6).into_diagnostic()?;
        let defined_in: String = row.get(7).into_diagnostic()?;
        let internal: bool = row.get(8).into_diagnostic()?;
        if file_family(&declared_in) != Some(Family::C)
            || file_family(&defined_in) != Some(Family::C)
            || (internal && !same_file && !is_header(&defined_in))
        {
            continue;
        }
        let pair = CDefinition {
            declaration: row.get(0).into_diagnostic()?,
            definition: row.get(1).into_diagnostic()?,
            used: row.get(9).into_diagnostic()?,
        };
        if same_name {
            declared_itself.insert(pair.definition);
            found.push(pair);
        } else {
            after_using.push(pair);
        }
    }
    after_using.retain(|pair| !declared_itself.contains(&pair.definition));
    found.extend(after_using);
    Ok(found)
}

#[cfg(test)]
#[path = "c_family_tests.rs"]
mod tests;
