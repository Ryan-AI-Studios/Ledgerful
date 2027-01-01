//! Which routes and data models of each changed file changed (0732): the index
//! extractors are run on both versions of the file and the results compared.

use crate::impact::enrichment::{EnrichmentContext, previous_version};
use crate::impact::packet::{
    ChangedFile, ImpactPacket, ModelChange, PreviousContent, RouteChange, SurfaceChanges,
    SymbolChange, primary_changes,
};
use crate::index::data_models::{ExtractedModel, is_in_generated_dir};
use crate::index::languages::{self, typescript::is_minified};
use crate::index::routes::ExtractedRoute;
use crate::index::symbols::{Symbol, SymbolKind};
use crate::util::fs::read_to_string_with_encoding;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Fill `packet.change_basis.surfaces`. Does nothing when already filled.
pub(crate) fn load(context: &EnrichmentContext, packet: &mut ImpactPacket) {
    if packet.change_basis.surfaces.is_some() {
        return;
    }
    previous_version::load(&context.project_root, packet);
    // When this fails a generated model keeps the higher weight.
    let generated = generated_dirs(context.storage.get_connection()).unwrap_or_default();
    let surfaces = compare(&context.project_root, &generated, packet);
    packet.change_basis.surfaces = Some(surfaces);
}

fn generated_dirs(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT dir_path FROM project_topology WHERE role = 'GENERATED'")?
        .query_map([], |row| row.get(0))?
        .collect()
}

/// A file without an entry was not compared, so all its routes and models stay
/// reasons.
fn compare(
    project_root: &Path,
    generated: &[String],
    packet: &ImpactPacket,
) -> BTreeMap<PathBuf, SurfaceChanges> {
    let mut surfaces = BTreeMap::new();
    // Prospective paths have no edit to compare.
    if packet.analysis_mode == "prospective" {
        return surfaces;
    }
    let Some(files) = packet.change_basis.files.as_ref() else {
        return surfaces;
    };
    let primaries = primary_changes(&packet.changes);
    // Once per run: a file can register hundreds of routes.
    let handlers = SymbolNames::new(packet, &primaries, is_handler_kind);
    let declarations = SymbolNames::new(packet, &primaries, is_declaration_kind);
    for &change in &primaries {
        let Some(basis) = files.get(&change.path) else {
            continue;
        };
        let new_path = change.path.as_path();
        let old_path = change.old_path.as_deref().unwrap_or(new_path);
        if !has_extractors(old_path) || !has_extractors(new_path) {
            continue;
        }
        let previous = match &basis.previous {
            PreviousContent::Absent => "",
            PreviousContent::Text(text) => text.as_str(),
            PreviousContent::Unknown => continue,
        };
        let deleted = change.status == "Deleted";
        let current = if deleted {
            String::new()
        } else {
            match read_to_string_with_encoding(&project_root.join(new_path)) {
                Ok(text) => text,
                Err(_) => continue,
            }
        };
        // A version with syntax errors can hide a route or a model.
        let readable = if deleted {
            parses(old_path, previous)
        } else if basis.previous == PreviousContent::Absent {
            parses(new_path, &current)
        } else {
            // The symbol comparison has parsed both versions.
            basis.comparison.removal_proven
        };
        if !readable {
            continue;
        }

        // Routes of a shortened script are not read, so one that was shortened
        // or restored between the versions says nothing about them.
        let shortened = is_minified(old_path, previous) || is_minified(new_path, &current);
        let routes_of = |path: &Path, text: &str| {
            if shortened {
                return Some(Vec::new());
            }
            languages::extract_routes(path, text, &[]).ok()
        };
        let routes = routes_of(old_path, previous)
            .zip(routes_of(new_path, &current))
            .map(|(before, after)| {
                route_changes(&before, &after, |route| {
                    handler_changed(&handlers, &change.path, route)
                })
            });
        let models = languages::extract_data_models(old_path, previous, &[])
            .ok()
            .zip(languages::extract_data_models(new_path, &current, &[]).ok())
            .map(|(before, after)| {
                let kind = |path: &Path, model: &ExtractedModel| {
                    if is_in_generated_dir(&path.to_string_lossy(), generated) {
                        "GENERATED".to_string()
                    } else {
                        model.model_kind.as_str().to_string()
                    }
                };
                let (equal, left) = pair(&before, &after, model_shape);
                let mut unmatched: HashMap<&str, usize> = HashMap::new();
                let mut changes = Vec::new();
                for (model, equal) in after.iter().zip(equal) {
                    if !equal {
                        *unmatched.entry(model.model_name.as_str()).or_default() += 1;
                    }
                    if !equal || declarations.changed(&change.path, &model.model_name) {
                        changes.push(ModelChange {
                            name: model.model_name.clone(),
                            kind: kind(new_path, model),
                            removed: false,
                            added: !before.iter().any(|b| b.model_name == model.model_name),
                        });
                    }
                }
                for model in left {
                    // One with the same name in the new version replaces it.
                    if let Some(count) = unmatched.get_mut(model.model_name.as_str())
                        && *count > 0
                    {
                        *count -= 1;
                        continue;
                    }
                    changes.push(ModelChange {
                        name: model.model_name.clone(),
                        kind: kind(old_path, model),
                        removed: true,
                        added: false,
                    });
                }
                changes
            });

        surfaces.insert(change.path.clone(), SurfaceChanges { routes, models });
    }
    surfaces
}

/// The languages whose route and model extractors read the file.
fn has_extractors(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("rs" | "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go")
    )
}

/// Whether the grammar of the extractors reads `text` without errors.
fn parses(path: &Path, text: &str) -> bool {
    languages::syntax_facts(path, text).is_some_and(|facts| !facts.has_errors)
}

fn is_handler_kind(_: &ChangedFile, sym: &Symbol) -> bool {
    matches!(
        sym.kind,
        SymbolKind::Function | SymbolKind::Method | SymbolKind::Variable | SymbolKind::Constant
    )
}

fn is_declaration_kind(file: &ChangedFile, sym: &Symbol) -> bool {
    match sym.kind {
        SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Class | SymbolKind::Interface => true,
        // In Rust this kind is an `impl` block or a re-export, not a declaration.
        SymbolKind::Type => file.path.extension().is_none_or(|e| e != "rs"),
        _ => false,
    }
}

/// The symbols of one kind in the changed files, by name, with whether one of
/// that name is not proven unchanged.
struct SymbolNames<'a> {
    files: HashMap<&'a Path, HashMap<&'a str, bool>>,
    changed_anywhere: HashSet<&'a str>,
}

impl<'a> SymbolNames<'a> {
    fn new(
        packet: &ImpactPacket,
        primaries: &[&'a ChangedFile],
        wanted: fn(&ChangedFile, &Symbol) -> bool,
    ) -> Self {
        let mut files: HashMap<&'a Path, HashMap<&'a str, bool>> = HashMap::new();
        let mut changed_anywhere = HashSet::new();
        for &file in primaries {
            for sym in file.symbols.iter().flatten() {
                if !wanted(file, sym) {
                    continue;
                }
                let changed = packet.symbol_change(file, sym) != Some(SymbolChange::Unchanged);
                *files
                    .entry(file.path.as_path())
                    .or_default()
                    .entry(sym.name.as_str())
                    .or_default() |= changed;
                if changed {
                    changed_anywhere.insert(sym.name.as_str());
                }
            }
        }
        Self {
            files,
            changed_anywhere,
        }
    }

    /// `None` when `file` has no symbol of that name.
    fn in_file(&self, file: &Path, name: &str) -> Option<bool> {
        self.files.get(file)?.get(name).copied()
    }

    /// The symbol of `file` decides; without one, any other changed file does.
    fn changed(&self, file: &Path, name: &str) -> bool {
        self.in_file(file, name)
            .unwrap_or_else(|| self.changed_anywhere.contains(name))
    }
}

/// Whether the handler, or a function that the registration names, changed.
fn handler_changed(handlers: &SymbolNames, file: &Path, route: &ExtractedRoute) -> bool {
    handlers.changed(file, &route.handler_name)
        || route
            .arguments
            .iter()
            .flat_map(|argument| identifiers(argument))
            .any(|(name, routing_call)| {
                if routing_call {
                    // `get(..)` is the router's, unless this file has its own.
                    handlers.in_file(file, name) == Some(true)
                } else {
                    handlers.changed(file, name)
                }
            })
}

const ROUTING_METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "head", "options", "trace", "any", "route",
];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Every identifier of `text`, also inside strings and comments: one too many
/// is better than one too few. The flag marks the call of a routing method.
fn identifiers(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let tail = &rest[rest.find(is_word)?..];
        let end = tail.find(|c| !is_word(c)).unwrap_or(tail.len());
        let (name, after) = tail.split_at(end);
        rest = after;
        let routing_call = after.starts_with('(') && ROUTING_METHODS.contains(&name);
        Some((name, routing_call))
    })
}

/// Pair equal items by number: whether each item of `after` has an equal one
/// in `before`, and the items of `before` that are left over.
fn pair<'a, T>(before: &'a [T], after: &[T], shape: fn(&T) -> String) -> (Vec<bool>, Vec<&'a T>) {
    let mut unused: BTreeMap<String, Vec<&'a T>> = BTreeMap::new();
    for item in before {
        unused.entry(shape(item)).or_default().push(item);
    }
    let equal = after
        .iter()
        .map(|item| unused.get_mut(&shape(item)).and_then(Vec::pop).is_some())
        .collect();
    (equal, unused.into_values().flatten().collect())
}

fn model_shape(model: &ExtractedModel) -> String {
    format!(
        "{:?}",
        (&model.model_name, &model.model_kind, &model.evidence)
    )
}

/// Without the indentation, which moved code can change.
fn code_lines(parts: &[String]) -> Vec<&str> {
    parts
        .iter()
        .flat_map(|part| part.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

/// What makes two routes the same. Not the evidence: it keeps the indentation
/// of inline handlers.
fn route_shape(route: &ExtractedRoute) -> String {
    format!(
        "{:?}",
        (
            &route.method,
            &route.path_pattern,
            &route.handler_name,
            &route.framework,
            &route.route_source,
            &route.mount_prefix,
            route.is_dynamic,
            &route.auth_requirements,
            &route.schema_refs,
            code_lines(&route.arguments),
            code_lines(&route.router_calls),
        )
    )
}

fn route_changes(
    before: &[ExtractedRoute],
    after: &[ExtractedRoute],
    handler_changed: impl Fn(&ExtractedRoute) -> bool,
) -> Vec<RouteChange> {
    let (equal, left) = pair(before, after, route_shape);
    let mut unmatched: HashMap<(&str, &str), usize> = HashMap::new();
    let mut changes = Vec::new();
    for (route, equal) in after.iter().zip(equal) {
        if !equal {
            *unmatched
                .entry((&route.method, &route.path_pattern))
                .or_default() += 1;
        }
        if !equal || handler_changed(route) {
            changes.push(RouteChange {
                method: route.method.clone(),
                path_pattern: route.path_pattern.clone(),
                framework: route.framework.clone(),
                own_prefix: route.mount_prefix.clone(),
                router: route.router.clone(),
                removed: false,
                added: !before
                    .iter()
                    .any(|b| b.method == route.method && b.path_pattern == route.path_pattern),
            });
        }
    }
    for route in left {
        // One with the same method and path in the new version replaces it.
        if let Some(count) =
            unmatched.get_mut(&(route.method.as_str(), route.path_pattern.as_str()))
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        changes.push(RouteChange {
            method: route.method.clone(),
            path_pattern: route.path_pattern.clone(),
            framework: route.framework.clone(),
            own_prefix: route.mount_prefix.clone(),
            router: route.router.clone(),
            removed: true,
            added: false,
        });
    }
    changes
}

#[cfg(test)]
mod tests;
