use std::collections::{HashMap, HashSet};

use crate::index::entrypoint::{EntrypointKind, SymbolClassification};
use crate::index::symbols::Symbol;

/// Detect entry points in Rust source code.
pub fn detect_rust_entrypoints(content: &str, symbols: &[Symbol]) -> Vec<SymbolClassification> {
    let mut results = Vec::new();
    let mut has_entrypoint = false;
    let mut has_handler = false;

    // First pass: detect attributes and main function via tree-sitter
    let attr_map = parse_rust_attributes(content);

    // The attributes go by name. A function and its test can share one (0783): then
    // only the one with the mark of the index is the test.
    let marked: HashSet<&str> = symbols
        .iter()
        .filter(|symbol| symbol.metadata.contains_key("test"))
        .map(|symbol| symbol.name.as_str())
        .collect();

    for (position, symbol) in symbols.iter().enumerate() {
        // Check for #[test] or #[tokio::test]
        if attr_map
            .get(&symbol.name)
            .is_some_and(|attrs| attrs.iter().any(|a| a == "test" || a == "tokio::test"))
            && (symbol.metadata.contains_key("test") || !marked.contains(symbol.name.as_str()))
        {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Test,
                confidence: 1.0,
                evidence: "Rust test function".to_string(),
            });
            continue;
        }

        // Check for extern "C"
        if symbol
            .metadata
            .get("abi")
            .is_some_and(|abi| abi.contains("\"C\""))
        {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Ffi,
                confidence: 1.0,
                evidence: "Extern C function".to_string(),
            });
            continue;
        }

        // Check for proc-macros
        if symbol.metadata.contains_key("macro") {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Macro,
                confidence: 1.0,
                evidence: "Rust procedural macro".to_string(),
            });
            continue;
        }

        // Check for FFI (extern "C")
        if let Some(abi) = symbol.metadata.get("abi")
            && (abi.contains("\"C\"") || abi.contains("\"system\""))
        {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Ffi,
                confidence: 1.0,
                evidence: format!("FFI export ({})", abi),
            });
            continue;
        }

        // Feature gates are public API. Exact `#[cfg(test)]` is a test
        // helper (0510), not a feature gate, so dead-code can omit it until
        // `--include-tests`. Other `cfg` predicates stay public API.
        if let Some(cfg) = symbol.metadata.get("cfg")
            && !crate::index::languages::rust::symbols::cfg_attr_is_exact_test(cfg)
        {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::PublicApi,
                confidence: 0.8,
                evidence: format!("Feature gated: {}", cfg),
            });
            continue;
        }

        // Check for re-exports
        if symbol.metadata.contains_key("reexport") {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::PublicApi,
                confidence: 1.0,
                evidence: "Public re-export".to_string(),
            });
            continue;
        }

        if symbol.kind != crate::index::symbols::SymbolKind::Function {
            continue;
        }

        // Check for #[tokio::main] or #[actix_web::main] — these are ENTRYPOINT
        if attr_map.get(&symbol.name).is_some_and(|attrs| {
            attrs
                .iter()
                .any(|a| a == "tokio::main" || a == "actix_web::main")
        }) {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Entrypoint,
                confidence: 1.0,
                evidence: "Async entry point attribute".to_string(),
            });
            has_entrypoint = true;
            continue;
        }

        // Check for HTTP handler attributes
        if attr_map
            .get(&symbol.name)
            .is_some_and(|attrs| attrs.iter().any(|a| is_rust_handler_attr(a)))
        {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Handler,
                confidence: 1.0,
                evidence: "HTTP handler attribute".to_string(),
            });
            has_handler = true;
            continue;
        }

        // A caller in another language is not linked (0753), so the export
        // itself says that the function is used.
        if attr_map
            .get(&symbol.name)
            .is_some_and(|attrs| attrs.iter().any(|a| is_foreign_export_attr(a)))
        {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::PublicApi,
                confidence: 1.0,
                evidence: "Exported to another language".to_string(),
            });
            continue;
        }

        // Check for fn main()
        if symbol.name == "main" && !symbol.is_public {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::Entrypoint,
                confidence: 1.0,
                evidence: "Rust main function".to_string(),
            });
            has_entrypoint = true;
            continue;
        }

        // Public function — will be classified later based on whether entrypoints exist
        if symbol.is_public {
            results.push(SymbolClassification {
                position: Some(position),
                symbol_name: symbol.name.clone(),
                kind: EntrypointKind::PublicApi,
                confidence: 0.7,
                evidence: "Public function".to_string(),
            });
            continue;
        }

        // Internal function
        results.push(SymbolClassification {
            position: Some(position),
            symbol_name: symbol.name.clone(),
            kind: EntrypointKind::Internal,
            confidence: 1.0,
            evidence: "Internal function".to_string(),
        });
    }

    // If no entrypoints or handlers found, all PublicApi classifications are correct.
    // If entrypoints exist, PublicApi should stay as-is (they are public API surface).
    // If no entrypoints and no handlers, all public fns should be PUBLIC_API with
    // updated evidence.
    if !has_entrypoint && !has_handler {
        for r in &mut results {
            if r.kind == EntrypointKind::PublicApi {
                r.evidence =
                    "no entry point found; all public symbols labeled as public API".to_string();
            }
        }
    }

    results
}

/// Attributes that export a Rust function to JavaScript, Python or another
/// foreign caller.
fn is_foreign_export_attr(attr: &str) -> bool {
    attr == "uniffi::export"
        || matches!(
            attr.rsplit("::").next(),
            Some("wasm_bindgen" | "napi" | "pyfunction" | "pymodule" | "no_mangle")
        )
}

pub fn is_rust_handler_attr(attr: &str) -> bool {
    let handler_prefixes = [
        "actix_web::get",
        "actix_web::post",
        "actix_web::put",
        "actix_web::delete",
        "actix_web::patch",
        "axum::routing::get",
        "axum::routing::post",
        "axum::routing::put",
        "axum::routing::delete",
        "axum::routing::patch",
        "rocket::get",
        "rocket::post",
        "rocket::put",
        "rocket::delete",
        "rocket::patch",
    ];
    handler_prefixes.iter().any(|p| attr.starts_with(p))
}

/// Parse Rust source to extract a map of function name -> list of attribute paths.
pub fn parse_rust_attributes(content: &str) -> HashMap<String, Vec<String>> {
    use crate::index::query_cache;
    use tree_sitter::{Parser, QueryCursor, StreamingIterator};

    let mut parser = Parser::new();
    let language = tree_sitter_rust::LANGUAGE;
    if parser.set_language(&language.into()).is_err() {
        return HashMap::new();
    }

    let tree = match parser.parse(content, None) {
        Some(t) => t,
        None => return HashMap::new(),
    };

    // Query for function_item nodes and their preceding attributes
    let query = match query_cache::get(&query_cache::RUST_ATTRIBUTES) {
        Ok(q) => q,
        Err(_) => return HashMap::new(),
    };

    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), content.as_bytes());

    let mut attr_map: HashMap<String, Vec<String>> = HashMap::new();

    // Walk the tree manually to find function_items with their attribute items
    fn walk_tree(
        node: tree_sitter::Node,
        content: &str,
        attr_map: &mut HashMap<String, Vec<String>>,
    ) {
        let mut pending_attrs: Vec<String> = Vec::new();

        for i in 0..node.child_count() {
            let child = node.child(i).unwrap();
            match child.kind() {
                "attribute_item" => {
                    if let Ok(attr_text) = child.utf8_text(content.as_bytes()) {
                        // Extract attribute path from #[attr_path] or #[attr_path::nested]
                        let path = extract_rust_attr_path(attr_text);
                        pending_attrs.push(path);
                    }
                }
                "inner_attribute_item" => {
                    // Inner attributes (#![]) don't apply to functions, skip
                }
                "function_item" => {
                    // Get function name
                    for j in 0..child.child_count() {
                        let fc = child.child(j).unwrap();
                        if fc.kind() == "identifier"
                            && let Ok(name) = fc.utf8_text(content.as_bytes())
                        {
                            // A namesake must not take them away.
                            attr_map
                                .entry(name.to_string())
                                .or_default()
                                .extend(pending_attrs.iter().cloned());
                        }
                    }
                    pending_attrs.clear();
                    // Also recurse into function body for nested functions
                    walk_tree(child, content, attr_map);
                }
                _ => {
                    // Reset pending attrs for non-attribute, non-function siblings
                    // unless it's a block that might contain both
                    if child.kind() != "declaration_list"
                        && child.kind() != "block"
                        && child.kind() != "mod_item"
                    {
                        pending_attrs.clear();
                    }
                    walk_tree(child, content, attr_map);
                }
            }
        }
    }

    walk_tree(tree.root_node(), content, &mut attr_map);

    // Also consume the query cursor to avoid unused variable warning
    while matches.next().is_some() {}

    attr_map
}

pub fn extract_rust_attr_path(attr_text: &str) -> String {
    // #[attr_path(args)] or #[attr::path(args)]
    // Strip #[ and trailing ] and any parenthesized arguments
    let trimmed = attr_text
        .trim()
        .trim_start_matches("#[")
        .trim_end_matches(']');
    // `#[unsafe(no_mangle)]` names the attribute inside.
    let trimmed = trimmed
        .strip_prefix("unsafe(")
        .map_or(trimmed, |inner| inner.trim_end_matches(')'));

    // Find the ( and take everything before it
    if let Some(paren_pos) = trimmed.find('(') {
        trimmed[..paren_pos].to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::index::entrypoint::EntrypointKind;
    use crate::index::symbols::{Symbol, SymbolKind};

    #[test]
    fn test_rust_entrypoint_main() {
        let content = r#"
fn main() {
    println!("hello");
}
"#;
        let symbols = vec![Symbol {
            name: "main".to_string(),
            kind: SymbolKind::Function,
            is_public: false,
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
        let results = detect_rust_entrypoints(content, &symbols);
        assert!(
            results
                .iter()
                .any(|r| r.kind == EntrypointKind::Entrypoint && r.symbol_name == "main")
        );
    }

    #[test]
    fn test_rust_entrypoint_test() {
        let content = r#"
#[test]
fn test_foo() {
    assert_eq!(1, 1);
}
"#;
        let symbols = vec![Symbol {
            name: "test_foo".to_string(),
            kind: SymbolKind::Function,
            is_public: false,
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
        let results = detect_rust_entrypoints(content, &symbols);
        assert!(
            results
                .iter()
                .any(|r| r.kind == EntrypointKind::Test && r.symbol_name == "test_foo")
        );
    }

    #[test]
    fn test_rust_entrypoint_public_api_library() {
        let content = r#"
pub fn my_lib_fn() -> i32 { 42 }
pub fn another_pub() -> bool { true }
"#;
        let symbols = vec![
            Symbol {
                name: "my_lib_fn".to_string(),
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
            },
            Symbol {
                name: "another_pub".to_string(),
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
            },
        ];
        let results = detect_rust_entrypoints(content, &symbols);
        let pub_apis: Vec<_> = results
            .iter()
            .filter(|r| r.kind == EntrypointKind::PublicApi)
            .collect();
        assert_eq!(pub_apis.len(), 2);
        assert!(
            pub_apis
                .iter()
                .any(|r| r.evidence.contains("no entry point found"))
        );
    }

    #[test]
    fn test_rust_entrypoint_handler() {
        let content = r#"
#[actix_web::get("/users")]
async fn get_users() -> HttpResponse {
    HttpResponse::Ok().finish()
}
"#;
        let symbols = vec![Symbol {
            name: "get_users".to_string(),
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
        let results = detect_rust_entrypoints(content, &symbols);
        assert!(
            results
                .iter()
                .any(|r| r.kind == EntrypointKind::Handler && r.symbol_name == "get_users")
        );
    }

    /// 0753: calls from JavaScript or Python are not linked to Rust.
    #[test]
    fn functions_exported_to_another_language_are_public_api() {
        let content = r#"
#[wasm_bindgen(js_name = drawAll)]
fn render() {}
#[pyo3::pyfunction]
fn score() {}
#[napi]
fn hash() {}
#[uniffi::export]
fn open() {}
#[unsafe(no_mangle)]
fn plain_export() {}
#[inline]
fn hidden() {}
fn main() {}
"#;
        let exported = ["render", "score", "hash", "open", "plain_export"];
        let symbols: Vec<Symbol> = exported
            .iter()
            .chain(&["hidden", "main"])
            .map(|name| Symbol {
                name: (*name).to_string(),
                kind: SymbolKind::Function,
                is_public: false,
                cognitive_complexity: None,
                cyclomatic_complexity: None,
                line_start: None,
                line_end: None,
                qualified_name: None,
                byte_start: None,
                byte_end: None,
                entrypoint_kind: None,
                metadata: BTreeMap::new(),
            })
            .collect();
        let results = detect_rust_entrypoints(content, &symbols);
        for row in &results {
            let is_export = exported.contains(&row.symbol_name.as_str());
            assert_eq!(
                row.kind == EntrypointKind::PublicApi,
                is_export,
                "{}",
                row.symbol_name
            );
        }
        assert_eq!(results.len(), symbols.len());
    }

    #[test]
    fn exact_cfg_test_is_not_a_feature_gated_public_api() {
        // The file carries an entry point: the "no entry point found" post-pass
        // rewrites the evidence of every PublicApi row, so the "Feature gated"
        // evidence asserted below only survives when that pass does not fire.
        let content = "#[cfg(test)]\nfn cfg_test_helper() {}\nfn main() {}\n";
        let mut cfg_test = BTreeMap::new();
        cfg_test.insert("cfg".to_string(), "#[cfg(test)]".to_string());
        let mut feature = BTreeMap::new();
        feature.insert("cfg".to_string(), "#[cfg(feature = \"extra\")]".to_string());
        let symbols = vec![
            Symbol {
                name: "cfg_test_helper".to_string(),
                kind: SymbolKind::Function,
                is_public: false,
                cognitive_complexity: None,
                cyclomatic_complexity: None,
                line_start: None,
                line_end: None,
                qualified_name: None,
                byte_start: None,
                byte_end: None,
                entrypoint_kind: None,
                metadata: cfg_test,
            },
            Symbol {
                name: "gated".to_string(),
                kind: SymbolKind::Function,
                is_public: false,
                cognitive_complexity: None,
                cyclomatic_complexity: None,
                line_start: None,
                line_end: None,
                qualified_name: None,
                byte_start: None,
                byte_end: None,
                entrypoint_kind: None,
                metadata: feature,
            },
            Symbol {
                name: "main".to_string(),
                kind: SymbolKind::Function,
                is_public: false,
                cognitive_complexity: None,
                cyclomatic_complexity: None,
                line_start: None,
                line_end: None,
                qualified_name: None,
                byte_start: None,
                byte_end: None,
                entrypoint_kind: None,
                metadata: BTreeMap::new(),
            },
        ];
        let results = detect_rust_entrypoints(content, &symbols);
        let helper = results
            .iter()
            .find(|row| row.symbol_name == "cfg_test_helper")
            .expect("cfg_test_helper");
        assert_eq!(helper.kind, EntrypointKind::Internal);
        let gated = results
            .iter()
            .find(|row| row.symbol_name == "gated")
            .expect("gated");
        assert_eq!(gated.kind, EntrypointKind::PublicApi);
        assert!(gated.evidence.contains("Feature gated"));
    }

    #[test]
    fn stacked_cfg_private_fn_is_internal() {
        let content = r#"
            #[cfg(feature = "x")]
            #[cfg(test)]
            fn helper() {}

            #[cfg(feature = "extra")]
            fn gated() {}

            #[cfg(feature = "x")]
            #[cfg(test)]
            pub fn shown() {}

            fn main() {}
        "#;
        let symbols = crate::index::languages::rust::symbols::extract_symbols(content)
            .expect("extract")
            .expect("symbols");
        let results = detect_rust_entrypoints(content, &symbols);
        let helper = results
            .iter()
            .find(|row| row.symbol_name == "helper")
            .expect("helper");
        assert_eq!(helper.kind, EntrypointKind::Internal);
        let gated = results
            .iter()
            .find(|row| row.symbol_name == "gated")
            .expect("gated");
        assert_eq!(gated.kind, EntrypointKind::PublicApi);
        assert!(gated.evidence.contains("Feature gated"));
        let shown = results
            .iter()
            .find(|row| row.symbol_name == "shown")
            .expect("shown");
        assert_eq!(shown.kind, EntrypointKind::PublicApi);
        assert_eq!(shown.evidence, "Public function");
        assert!(!shown.evidence.contains("Feature gated"));
    }

    #[test]
    fn test_extract_rust_attr_path() {
        assert_eq!(extract_rust_attr_path("#[test]"), "test");
        assert_eq!(extract_rust_attr_path("#[tokio::test]"), "tokio::test");
        assert_eq!(
            extract_rust_attr_path("#[actix_web::get(\"/users\")]"),
            "actix_web::get"
        );
        assert_eq!(extract_rust_attr_path("#[derive(Debug)]"), "derive");
    }
}
