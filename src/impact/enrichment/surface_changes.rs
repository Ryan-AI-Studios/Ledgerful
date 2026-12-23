//! Which routes and data models of each changed file changed (0732): the index
//! extractors are run on both versions of the file and the results compared.

use crate::impact::enrichment::{EnrichmentContext, previous_version};
use crate::impact::packet::{
    ChangedFile, ImpactPacket, ModelChange, PreviousContent, RouteChange, SurfaceChanges,
    SymbolChange, primary_changes,
};
use crate::index::data_models::{ExtractedModel, is_in_generated_dir};
use crate::index::languages;
use crate::index::routes::ExtractedRoute;
use crate::index::symbols::{Symbol, SymbolKind};
use crate::util::fs::read_to_string_with_encoding;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap};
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
            // The symbol comparison has parsed both versions, but it reads
            // `.tsx` with another grammar than the extractors do.
            basis.comparison.removal_proven
                && (!is_tsx(old_path) || parses(old_path, previous))
                && (!is_tsx(new_path) || parses(new_path, &current))
        };
        if !readable {
            continue;
        }

        let routes = languages::extract_routes(old_path, previous, &[])
            .ok()
            .zip(languages::extract_routes(new_path, &current, &[]).ok())
            .map(|(before, after)| {
                route_changes(&before, &after, |name| {
                    symbol_changed(packet, &primaries, change, name, is_handler_kind)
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
                    if !equal
                        || symbol_changed(
                            packet,
                            &primaries,
                            change,
                            &model.model_name,
                            is_declaration_kind,
                        )
                    {
                        changes.push(ModelChange {
                            name: model.model_name.clone(),
                            kind: kind(new_path, model),
                            removed: false,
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
        Some("rs" | "ts" | "tsx" | "py" | "go")
    )
}

fn is_tsx(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "tsx")
}

/// Whether the grammar of the extractors reads `text` without errors.
fn parses(path: &Path, text: &str) -> bool {
    let path = if is_tsx(path) {
        path.with_extension("ts")
    } else {
        path.to_path_buf()
    };
    languages::syntax_facts(&path, text).is_some_and(|facts| !facts.has_errors)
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

/// Whether a symbol called `name` is not proven unchanged: one of `file`, or
/// when it has none, one of another changed file.
fn symbol_changed(
    packet: &ImpactPacket,
    primaries: &[&ChangedFile],
    file: &ChangedFile,
    name: &str,
    wanted: fn(&ChangedFile, &Symbol) -> bool,
) -> bool {
    let changed = |owner: &ChangedFile, sym: &Symbol| {
        packet.symbol_change(owner, sym) != Some(SymbolChange::Unchanged)
    };
    let mut found_here = false;
    for sym in file.symbols.iter().flatten() {
        if sym.name == name && wanted(file, sym) {
            if changed(file, sym) {
                return true;
            }
            found_here = true;
        }
    }
    !found_here
        && primaries
            .iter()
            .filter(|other| other.path != file.path)
            .any(|other| {
                other
                    .symbols
                    .iter()
                    .flatten()
                    .any(|sym| sym.name == name && wanted(other, sym) && changed(other, sym))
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

/// What makes two routes the same. Not the evidence: it keeps the indentation
/// of inline handlers.
fn route_shape(route: &ExtractedRoute) -> String {
    let arguments: Vec<&str> = route
        .arguments
        .iter()
        .flat_map(|argument| argument.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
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
            arguments,
        )
    )
}

/// The handler of the route, and every argument that is only a name, so that
/// the handler behind a middleware counts too.
fn handler_names(route: &ExtractedRoute) -> impl Iterator<Item = &str> {
    let named = route
        .arguments
        .iter()
        .map(|argument| argument.trim())
        .filter(|argument| {
            argument
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':'))
        })
        .filter_map(|argument| argument.rsplit(['.', ':']).next());
    std::iter::once(route.handler_name.as_str())
        .chain(named)
        .filter(|name| !name.is_empty())
}

fn route_changes(
    before: &[ExtractedRoute],
    after: &[ExtractedRoute],
    handler_changed: impl Fn(&str) -> bool,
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
        if !equal || handler_names(route).any(&handler_changed) {
            changes.push(RouteChange {
                method: route.method.clone(),
                path_pattern: route.path_pattern.clone(),
                removed: false,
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
            removed: true,
        });
    }
    changes
}

#[cfg(test)]
mod tests;
