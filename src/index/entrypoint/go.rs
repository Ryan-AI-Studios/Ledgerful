use std::collections::HashSet;
use std::path::Path;

use crate::index::entrypoint::{EntrypointKind, SymbolClassification};
use crate::index::symbols::{Symbol, SymbolKind};

/// The entry point and the handlers of a Go file: `main` of package `main`, and
/// the functions that routes of the file name. Change runs only: the index marks
/// no Go symbol.
pub(super) fn detect_go_entrypoints(
    path: &Path,
    content: &str,
    symbols: &[Symbol],
) -> Vec<SymbolClassification> {
    let package_main = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("package "))
        .is_some_and(|rest| rest.split_whitespace().next() == Some("main"));
    let routes = crate::index::languages::extract_routes(path, content, symbols);
    // `is_dynamic` of a Go route is about its path (`/items/{id}`), not its handler.
    let handlers: HashSet<String> = routes
        .unwrap_or_default()
        .into_iter()
        .map(|route| route.handler_name)
        .collect();

    symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| symbol.kind == SymbolKind::Function)
        .filter_map(|(position, symbol)| {
            let (kind, confidence, evidence) = if package_main && symbol.name == "main" {
                (EntrypointKind::Entrypoint, 1.0, "Go main function")
            } else if handlers.contains(&symbol.name) {
                (EntrypointKind::Handler, 0.9, "Go route handler")
            } else {
                return None;
            };
            Some(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind,
                confidence,
                evidence: evidence.to_string(),
            })
        })
        .collect()
}
