use std::collections::HashMap;
use std::path::Path;

use crate::index::entrypoint::{EntrypointKind, SymbolClassification};
use crate::index::languages::typescript::{select_ts_language, select_ts_query};
use crate::index::symbols::{Symbol, SymbolKind};

/// Detect entry points in TypeScript/JavaScript source code.
pub fn detect_typescript_entrypoints(
    content: &str,
    symbols: &[Symbol],
    file_path: &str,
) -> Vec<SymbolClassification> {
    let mut results = Vec::new();
    let file_name = file_path
        .rsplit('/')
        .next()
        .unwrap_or(file_path)
        .to_string();

    let is_entry_file = file_name.rsplit_once('.').is_some_and(|(stem, extension)| {
        matches!(stem, "main" | "index" | "server" | "app")
            && matches!(
                extension,
                "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts"
            )
    });

    let handler_routes = route_handlers(Path::new(file_path), content);
    let test_names = parse_typescript_tests(Path::new(file_path), content);
    let has_default_export = content.contains("export default");

    for (position, symbol) in symbols.iter().enumerate() {
        // Check if this is a test symbol
        if test_names.contains(&symbol.name) {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Test,
                confidence: 0.9,
                evidence: "TypeScript test function".to_string(),
            });
            continue;
        }

        // A route that names `getUser` never means a method or type of that name.
        if symbol.kind == SymbolKind::Function
            && let Some(route) = handler_routes.get(&symbol.name)
        {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Handler,
                confidence: 0.9,
                evidence: format!("Route handler: {}", route),
            });
            continue;
        }

        // Check if this is an entry point (from entry file name or default export)
        if is_entry_file && symbol.is_public {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Entrypoint,
                confidence: 0.8,
                evidence: format!("Entry point file: {}", file_name),
            });
            continue;
        }

        if has_default_export && symbol.is_public {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Entrypoint,
                confidence: 0.7,
                evidence: "Default export".to_string(),
            });
            continue;
        }

        // Public function in non-entry file
        if symbol.is_public {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::PublicApi,
                confidence: 0.7,
                evidence: "Public export".to_string(),
            });
            continue;
        }

        results.push(SymbolClassification {
            position: Some(position),
            symbol_name: symbol.name.clone(),
            kind: EntrypointKind::Internal,
            confidence: 1.0,
            evidence: "Internal symbol".to_string(),
        });
    }

    results
}

/// The functions that routes of this file name as their handler, with the route.
fn route_handlers(path: &Path, content: &str) -> HashMap<String, String> {
    let routes = crate::index::languages::extract_routes(path, content, &[]);
    let mut handlers = HashMap::new();
    for route in routes.unwrap_or_default() {
        // A handler that the call names by itself, not as `a.name` (0884).
        if route.arguments.contains(&route.handler_name) {
            handlers
                .entry(route.handler_name)
                .or_insert_with(|| format!("{} {}", route.method, route.path_pattern));
        }
    }
    handlers
}

pub fn parse_typescript_tests(path: &Path, content: &str) -> Vec<String> {
    use crate::index::query_cache;
    use tree_sitter::{Parser, QueryCursor, StreamingIterator};

    let mut test_names = Vec::new();
    let mut parser = Parser::new();
    let language = select_ts_language(Some(path));
    if parser.set_language(&language).is_err() {
        return test_names;
    }

    let Ok(tree) = crate::index::syntax_tree::parse(&mut parser, content) else {
        return test_names;
    };

    // Find describe() and it() and test() calls
    let query = match select_ts_query(
        path,
        &query_cache::TYPESCRIPT_TESTS,
        &query_cache::TSX_TESTS,
    ) {
        Ok(q) => q,
        Err(_) => return test_names,
    };

    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), content.as_bytes());

    let test_funcs = ["describe", "it", "test"];

    while let Some(m) = matches.next() {
        for capture in m.captures() {
            let name = query.capture_names()[capture.index as usize];
            if name == "func_name" {
                let func_name = capture.node.utf8_text(content.as_bytes()).unwrap_or("");
                if test_funcs.contains(&func_name) {
                    test_names.push(func_name.to_string());
                }
            }
        }
    }

    test_names
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::index::entrypoint::EntrypointKind;

    #[test]
    fn a_function_that_a_route_names_is_a_handler() {
        let content = "const router = Router();
async function getUser(req, res) { res.json(loadUser(req.params.id)); }
const createUser = async (req, res) => { res.end(); };
function requireAuth(req, res, next) { next(); }
function loadUser(id) { return { id }; }
router.get('/users/:id', getUser);
router.post('/users', requireAuth, createUser);
cache.get('users', loadUser);
class Store { getUser() { return 1; } }
class createUser {}
export default router;
";
        for file in ["src/users.ts", "src/users.js", "src/server.mjs"] {
            let symbols = crate::index::languages::parse_symbols(Path::new(file), content);
            let symbols = symbols.unwrap().unwrap();
            let found = detect_typescript_entrypoints(content, &symbols, file);
            let of = |name: &str| found.iter().find(|f| f.symbol_name == name).unwrap();
            assert_eq!(of("getUser").kind, EntrypointKind::Handler, "{file}");
            let getters = found.iter().filter(|f| f.symbol_name == "getUser");
            let kinds: Vec<&str> = getters.map(|f| f.kind.as_str()).collect();
            assert_eq!(kinds.len(), 2, "{file}");
            assert_eq!(kinds.iter().filter(|kind| **kind == "HANDLER").count(), 1);
            assert_eq!(of("getUser").evidence, "Route handler: GET /users/:id");
            let made = found.iter().filter(|f| f.symbol_name == "createUser");
            let kinds: Vec<&str> = made.map(|f| f.kind.as_str()).collect();
            assert_eq!(kinds.len(), 2, "{file}");
            assert_eq!(kinds.iter().filter(|kind| **kind == "HANDLER").count(), 1);
            assert_eq!(of("requireAuth").kind, EntrypointKind::Internal, "{file}");
            assert_eq!(of("loadUser").kind, EntrypointKind::Internal, "{file}");
        }
    }

    #[test]
    fn test_typescript_entry_file() {
        let content = r#"
export function handler() { }
"#;
        let symbols = vec![Symbol {
            name: "handler".to_string(),
            kind: SymbolKind::Function,
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: None,
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: BTreeMap::new(),
        }];
        let results = detect_typescript_entrypoints(content, &symbols, "server.ts");
        assert!(results.iter().any(|r| r.kind == EntrypointKind::Entrypoint));
    }
}
