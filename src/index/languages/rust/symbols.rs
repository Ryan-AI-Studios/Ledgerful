use super::call_facts;
use super::test_twins::{self, Place};
use crate::index::query_cache;
use crate::index::signature::{
    SignatureParam, SymbolSignatureParts, build_symbol_signature, write_signature_metadata,
};
use crate::index::symbols::{META_NARROWED_VISIBILITY, Symbol, SymbolKind};
use crate::index::syntax_tree::nodes_above;
use miette::{IntoDiagnostic, Result};
use std::collections::BTreeMap;
use tree_sitter::{Node, Parser, QueryCursor, StreamingIterator};

pub fn extract_symbols(content: &str) -> Result<Option<Vec<Symbol>>> {
    let mut parser = Parser::new();
    let language = tree_sitter_rust::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let query = query_cache::get(&query_cache::RUST_SYMBOLS)?;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), content.as_bytes());

    let mut symbols = Vec::new();
    let mut places: Vec<Place> = Vec::new();

    while let Some(m) = matches.next() {
        let mut name = String::new();
        let mut is_public = false;
        let mut kind = SymbolKind::Function;
        let mut metadata = BTreeMap::new();
        // Per match. Hoisting this above the match loop would freeze cfg
        // for every later symbol.
        let mut exact_test_stored = false;
        let mut symbol_node: Option<tree_sitter::Node> = None;
        // The nodes above `symbol_node`.
        let mut above = Vec::new();
        let mut skip = false;
        for capture in m.captures() {
            let capture_name = query.capture_names()[capture.index as usize];
            match capture_name {
                "name" => {
                    name = capture
                        .node
                        .utf8_text(content.as_bytes())
                        .into_diagnostic()?
                        .to_string();
                }
                "symbol" => {
                    let node = capture.node;
                    symbol_node = Some(node);
                    above = nodes_above(tree.root_node(), node);
                    match node.kind() {
                        "function_item" => kind = SymbolKind::Function,
                        // Trait method declarations (no default body). Same fields as
                        // function_item; classified as Method so contract surfaces are
                        // distinguishable from free functions.
                        "function_signature_item" => kind = SymbolKind::Method,
                        "struct_item" => kind = SymbolKind::Struct,
                        "enum_item" => kind = SymbolKind::Enum,
                        "trait_item" => kind = SymbolKind::Trait,
                        "mod_item" => kind = SymbolKind::Module,
                        "type_item" => kind = SymbolKind::Type,
                        "impl_item" => {
                            kind = SymbolKind::Type;
                            // Try to find the type name in the impl block
                            let mut walk = node.walk();
                            for child in node.children(&mut walk) {
                                if child.kind() == "type_identifier" {
                                    name = child
                                        .utf8_text(content.as_bytes())
                                        .into_diagnostic()?
                                        .to_string();
                                    break;
                                }
                            }
                            if name.is_empty() {
                                name = "impl".to_string();
                            }
                        }
                        "use_declaration" => {
                            // Only handle public re-exports
                            let mut cursor = node.walk();
                            let mut is_pub = false;
                            for child in node.children(&mut cursor) {
                                if child.kind() == "visibility_modifier" {
                                    is_pub = true;
                                    break;
                                }
                            }
                            if is_pub {
                                kind = SymbolKind::Type; // Fallback kind
                                is_public = true;
                                // Extract re-exported name(s)
                                name = extract_use_name(node, content);
                                metadata.insert("reexport".to_string(), "true".to_string());
                            } else {
                                skip = true;
                            }
                        }
                        _ => {}
                    }

                    // Check for visibility and metadata by looking at children and preceding siblings
                    let mut cursor = node.walk();
                    for child in node.children(&mut cursor) {
                        if child.kind() == "visibility_modifier" {
                            is_public = true;
                            // `pub(..)` and `crate` reach less far than `pub`.
                            if child.utf8_text(content.as_bytes()).ok().map(str::trim)
                                != Some("pub")
                            {
                                metadata.insert(
                                    META_NARROWED_VISIBILITY.to_string(),
                                    "true".to_string(),
                                );
                            }
                        }
                        if child.kind() == "abi"
                            && let Ok(abi_text) = child.utf8_text(content.as_bytes())
                        {
                            metadata.insert("abi".to_string(), abi_text.to_string());
                        }
                    }

                    // Check preceding siblings for attributes
                    if let Some(parent) = above.last() {
                        let mut pcursor = parent.walk();
                        let siblings: Vec<tree_sitter::Node> =
                            parent.children(&mut pcursor).collect();
                        if let Some(idx) = siblings.iter().position(|s| *s == node) {
                            // Accumulate derived trait names across all preceding
                            // `#[derive(...)]` attributes (there may be several).
                            // We union them and store sorted/deduped into
                            // `metadata["derived_traits"]` only when non-empty.
                            //
                            // DX4 design note: the plan literally says "Add a
                            // `derived_traits: Vec<String>` field to the parsed
                            // symbol metadata." We deliberately do NOT add a new
                            // field to `Symbol` — that would require a
                            // `project_symbols` DB schema change + migration +
                            // touching every language extractor's constructors.
                            // Instead we reuse the existing `metadata`
                            // BTreeMap (already used by `cfg`/`macro`/`abi`/
                            // `reexport` and persisted as a JSON string column),
                            // storing a deterministic comma-joined string. This
                            // is the faithful, lower-risk realization of the
                            // plan's intent and keeps read-back via
                            // `symbol.metadata.get("derived_traits")` trivial.
                            let mut derived: Vec<String> = Vec::new();
                            for i in (0..idx).rev() {
                                let sibling = siblings[i];
                                if sibling.kind() == "attribute_item" {
                                    if let Ok(attr_text) = sibling.utf8_text(content.as_bytes()) {
                                        if attr_text.contains("#[cfg(") && !exact_test_stored {
                                            if cfg_attr_is_exact_test(attr_text) {
                                                exact_test_stored = true;
                                            }
                                            metadata
                                                .insert("cfg".to_string(), attr_text.to_string());
                                        }
                                        if attr_text.contains("proc_macro") {
                                            metadata.insert(
                                                "macro".to_string(),
                                                "proc_macro".to_string(),
                                            );
                                        }
                                        if attr_text.contains("#[derive(") {
                                            derived.extend(parse_derive_traits(attr_text));
                                        } else if attr_text.contains("cfg_attr")
                                            && attr_text.contains("derive(")
                                        {
                                            // DX4 (codex Finding 2): capture
                                            // `derive(...)` nested inside a
                                            // `#[cfg_attr(..., derive(...))]`
                                            // attribute. `parse_derive_traits`
                                            // locates the first `derive(`
                                            // substring and matches parens by
                                            // depth, so it extracts the inner
                                            // derive list correctly. The
                                            // `else if` ensures a plain
                                            // `#[derive(...)]` (no `cfg_attr`)
                                            // only runs the original path and
                                            // is not double-counted.
                                            derived.extend(parse_derive_traits(attr_text));
                                        }
                                        // Persist #[test] / #[tokio::test] / #[rstest]
                                        // on Function metadata (path before `(`).
                                        // Copied locally — do not import entrypoint.
                                        if node.kind() == "function_item" {
                                            let attr_path = extract_rust_attr_path(attr_text);
                                            if matches!(
                                                attr_path.rsplit("::").next(),
                                                Some("test" | "rstest")
                                            ) {
                                                metadata
                                                    .insert("test".to_string(), "true".to_string());
                                            }
                                        }
                                    }
                                } else if sibling.kind() != "line_comment"
                                    && sibling.kind() != "block_comment"
                                {
                                    break;
                                }
                            }
                            if !derived.is_empty() {
                                // Sort + dedupe for deterministic storage so the
                                // scorer's penalty is stable across runs and
                                // index rebuilds.
                                derived.sort();
                                derived.dedup();
                                metadata.insert("derived_traits".to_string(), derived.join(","));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if !skip && let Some(node) = symbol_node {
            let byte_start = Some(node.start_byte() as i32);
            let byte_end = Some(node.end_byte() as i32);
            let line_start = Some((node.start_position().row + 1) as i32);
            let line_end = Some((node.end_position().row + 1) as i32);

            call_facts::record(node, &above, content, &mut metadata);

            // Populate signature metadata for free functions and trait method decls.
            if matches!(node.kind(), "function_item" | "function_signature_item")
                && !name.is_empty()
                && let Some(sig) = extract_rust_signature(node, content, &name)
            {
                write_signature_metadata(&mut metadata, &sig);
            }

            if !name.is_empty() {
                // Qualify methods so same-name symbols in one file do not collide:
                // - trait method decls → TraitName.method
                // - impl methods → TypeName.method (matches Go Receiver.method)
                // Free functions keep qualified_name: None.
                // Trait default methods are `function_item` inside `trait_item`
                // (body present); declarations without a body are
                // `function_signature_item`. Try impl first, then trait.
                // Codex R2 P3: qualify + promote trait defaults so same-name
                // methods do not collide as unqualified Functions.
                let qualified_name = match node.kind() {
                    "function_signature_item" => qualify_trait_method(node, &above, &name, content),
                    "function_item" => {
                        if let Some(qn) = qualify_impl_method(node, &above, &name, content) {
                            if let Some(trait_name) = impl_trait_base_name(node, &above, content) {
                                metadata.insert("impl_trait".to_string(), trait_name);
                            }
                            Some(qn)
                        } else if let Some(qn) = qualify_trait_method(node, &above, &name, content)
                        {
                            kind = SymbolKind::Method;
                            Some(qn)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                let place = Place::of(node, &above, content, metadata.contains_key("test"));
                place.mark(&mut metadata);
                places.push(place);
                symbols.push(Symbol {
                    name,
                    kind,
                    is_public,
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start,
                    line_end,
                    qualified_name,
                    byte_start,
                    byte_end,
                    entrypoint_kind: None,
                    metadata,
                });
            }
        }
    }

    crate::index::nesting::name_namesakes(&mut symbols);
    test_twins::separate(&mut symbols, &mut places);
    test_twins::separate_modules(&mut symbols, &mut places);
    call_facts::merge(&mut symbols);
    Ok(Some(symbols))
}

/// Extract a normalized signature from a Rust `function_item` or `function_signature_item`.
fn extract_rust_signature(
    node: Node<'_>,
    content: &str,
    name: &str,
) -> Option<crate::index::signature::SymbolSignature> {
    let modifiers = extract_function_modifiers(node, content);
    let params = extract_rust_params(node, content);
    let return_type = node
        .child_by_field_name("return_type")
        .and_then(|n| node_text_owned(n, content))
        .map(|s| s.trim().trim_start_matches("->").trim().to_string())
        .filter(|s| !s.is_empty());

    let parts = SymbolSignatureParts {
        name: name.to_string(),
        modifiers,
        params,
        return_type,
    };
    Some(build_symbol_signature(&parts))
}

fn extract_function_modifiers(node: Node<'_>, content: &str) -> Vec<String> {
    let mut mods = Vec::new();
    // `function_modifiers` is a named child on both function_item and function_signature_item.
    if let Some(mod_node) = node.child_by_field_name("function_modifiers").or_else(|| {
        let mut c = node.walk();
        node.children(&mut c)
            .find(|ch| ch.kind() == "function_modifiers")
    }) {
        let mut c = mod_node.walk();
        for child in mod_node.children(&mut c) {
            match child.kind() {
                "async" | "const" | "unsafe" => {
                    if let Some(t) = node_text_owned(child, content) {
                        mods.push(t);
                    }
                }
                "extern_modifier" | "abi" => {
                    if let Some(t) = node_text_owned(child, content) {
                        // Collapse whitespace for stable shape text.
                        mods.push(t.split_whitespace().collect::<Vec<_>>().join(" "));
                    }
                }
                _ => {}
            }
        }
    } else {
        // Fallback: scan direct children for modifier keywords (some grammar layouts).
        let mut c = node.walk();
        for child in node.children(&mut c) {
            match child.kind() {
                "async" | "const" | "unsafe" => {
                    if let Some(t) = node_text_owned(child, content) {
                        mods.push(t);
                    }
                }
                _ => {}
            }
        }
    }
    mods
}

fn extract_rust_params(node: Node<'_>, content: &str) -> Vec<SignatureParam> {
    let Some(params_node) = node.child_by_field_name("parameters") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut c = params_node.walk();
    for child in params_node.children(&mut c) {
        match child.kind() {
            "parameter" => {
                let name = child
                    .child_by_field_name("pattern")
                    .and_then(|p| first_identifier(p, content));
                let type_text = child
                    .child_by_field_name("type")
                    .and_then(|t| node_text_owned(t, content));
                out.push(SignatureParam { name, type_text });
            }
            "self_parameter" => {
                let text = node_text_owned(child, content);
                out.push(SignatureParam {
                    name: Some("self".to_string()),
                    type_text: text,
                });
            }
            "variadic_parameter" => {
                out.push(SignatureParam {
                    name: None,
                    type_text: node_text_owned(child, content),
                });
            }
            _ => {}
        }
    }
    out
}

fn first_identifier(node: Node<'_>, content: &str) -> Option<String> {
    if matches!(node.kind(), "identifier" | "type_identifier") {
        return node_text_owned(node, content);
    }
    let mut c = node.walk();
    for child in node.children(&mut c) {
        if let Some(id) = first_identifier(child, content) {
            return Some(id);
        }
    }
    None
}

fn node_text_owned(node: Node<'_>, content: &str) -> Option<String> {
    node.utf8_text(content.as_bytes())
        .ok()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

/// `TraitName.method` when the signature item sits inside a `trait_item`.
///
/// Nested local `fn`s inside a default trait method body are **not**
/// qualified (stop at an intervening `function_item`).
pub(super) fn qualify_trait_method(
    _node: Node<'_>,
    above: &[Node<'_>],
    method_name: &str,
    content: &str,
) -> Option<String> {
    for n in above.iter().rev() {
        if n.kind() == "trait_item" {
            let trait_name = n
                .child_by_field_name("name")
                .and_then(|name_node| node_text_owned(name_node, content))?;
            return Some(format!("{trait_name}.{method_name}"));
        }
        // Nested local function inside a method body — not a trait method.
        if matches!(n.kind(), "function_item" | "function_signature_item") {
            return None;
        }
        if matches!(n.kind(), "source_file" | "mod_item") {
            return None;
        }
    }
    None
}

/// `TypeName.method` when a `function_item` is a **direct method** of an
/// `impl_item` (not a nested local function inside a method body).
///
/// Uses the impl's `type` field (not the first `type_identifier`) so
/// `impl Display for Foo` qualifies as `Foo.method`, not `Display.method`.
/// Free functions and nested locals return `None`.
///
/// Codex 0088 P2: walking past an intervening `function_item` mislabeled
/// `impl Foo { fn bar() { fn helper() {} } }` as `Foo.helper`.
pub(super) fn qualify_impl_method(
    _node: Node<'_>,
    above: &[Node<'_>],
    method_name: &str,
    content: &str,
) -> Option<String> {
    let impl_item = enclosing_direct_impl_item(above)?;
    let type_node = impl_item.child_by_field_name("type")?;
    let type_name = first_type_identifier(type_node, content)?;
    Some(format!("{type_name}.{method_name}"))
}

/// Same ancestor walk as [`qualify_impl_method`]: only a *direct* impl method
/// (not a nested local `fn`) yields `Some`.
fn enclosing_direct_impl_item<'tree>(above: &[Node<'tree>]) -> Option<Node<'tree>> {
    for &n in above.iter().rev() {
        if n.kind() == "impl_item" {
            return Some(n);
        }
        // Nested local `fn` inside a method (or free function) body: stop.
        if matches!(n.kind(), "function_item" | "function_signature_item") {
            return None;
        }
        if matches!(n.kind(), "source_file" | "mod_item" | "trait_item") {
            return None;
        }
    }
    None
}

/// Unqualified trait ident on `impl Trait for Type` methods (`Display`, not
/// `std::fmt::Display`). Inherent impls, trait declarations, nested locals,
/// and negative `impl !Trait` return `None`.
fn impl_trait_base_name(_node: Node<'_>, above: &[Node<'_>], content: &str) -> Option<String> {
    let impl_item = enclosing_direct_impl_item(above)?;
    if impl_item_is_negative(impl_item) {
        return None;
    }
    let trait_node = impl_item.child_by_field_name("trait")?;
    trait_base_identifier(trait_node, content)
}

fn impl_item_is_negative(impl_item: Node<'_>) -> bool {
    let mut c = impl_item.walk();
    impl_item.children(&mut c).any(|ch| ch.kind() == "!")
}

fn trait_base_identifier(node: Node<'_>, content: &str) -> Option<String> {
    match node.kind() {
        "type_identifier" => node_text_owned(node, content),
        "scoped_type_identifier" => node
            .child_by_field_name("name")
            .and_then(|n| node_text_owned(n, content))
            .or_else(|| first_type_identifier(node, content)),
        "generic_type" => node
            .child_by_field_name("type")
            .and_then(|n| trait_base_identifier(n, content)),
        _ => first_type_identifier(node, content),
    }
}

/// First `type_identifier` under a type node (handles plain and generic types).
fn first_type_identifier(node: Node<'_>, content: &str) -> Option<String> {
    if node.kind() == "type_identifier" {
        return node_text_owned(node, content);
    }
    let mut c = node.walk();
    for child in node.children(&mut c) {
        if let Some(id) = first_type_identifier(child, content) {
            return Some(id);
        }
    }
    None
}

/// Attribute path before `(` / trailing `]`.
///
/// Copied from `index::entrypoint::extract_rust_attr_path` — do not import
/// that module from `languages::rust` (cycle: entrypoint already uses `Symbol`).
fn extract_rust_attr_path(attr_text: &str) -> String {
    let trimmed = attr_text
        .trim()
        .trim_start_matches("#[")
        .trim_end_matches(']');

    if let Some(paren_pos) = trimmed.find('(') {
        trimmed[..paren_pos].to_string()
    } else {
        trimmed.to_string()
    }
}

fn extract_use_name(node: tree_sitter::Node, content: &str) -> String {
    let mut last_ident = String::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.kind() == "identifier" || n.kind() == "type_identifier" {
            last_ident = n.utf8_text(content.as_bytes()).unwrap_or("").to_string();
        }
        let mut c = n.walk();
        let children: Vec<_> = n.children(&mut c).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    last_ident
}

/// Extracts the trait identifiers from a `#[derive(...)]` attribute string.
///
/// Handles the common forms:
/// - `#[derive(Serialize, Deserialize)]`
/// - `#[derive(Debug)]`
///
/// For path-qualified derives such as `#[derive(serde::Serialize)]`, only the
/// last path segment (`Serialize`) is captured — this is the identifier that
/// matters for the implicit-usage heuristic (serde, Debug, etc. are recognized
/// by their final segment). Whitespace inside the parens is tolerated.
///
/// Trait names are Rust identifiers (ASCII alphanumerics + underscore, starting
/// with a non-digit). Anything else inside the parens (e.g. attributes nested
/// in derives via `#[derive(Debug)]` style) is skipped gracefully — we simply
/// don't emit a non-identifier token.
fn parse_derive_traits(attr_text: &str) -> Vec<String> {
    // Locate the first `#[derive(` ... matching close paren. The tree-sitter
    // `attribute_item` text is the full `#[derive(...)]`, possibly with nested
    // parens in rare cases. We scan to the first `derive(` and then take the
    // matching `)` using a depth counter so nested parens don't trip us.
    let key = "derive(";
    let Some(start) = attr_text.find(key) else {
        return Vec::new();
    };
    let body_start = start + key.len();
    let mut depth = 1usize;
    let mut body_end = attr_text.len();
    for (i, ch) in attr_text[body_start..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    body_end = body_start + i;
                    break;
                }
            }
            _ => {}
        }
    }
    let body = &attr_text[body_start..body_end];

    body.split(',')
        .map(|t| t.trim())
        .filter_map(|t| {
            // Strip any trailing nested attribute bracket group like
            // `Foo #[bar]` (rare in derives); take everything up to the
            // first whitespace/`#` and then take the last `::` segment.
            let token = t.split(|c: char| c.is_whitespace() || c == '#').next()?;
            let token = token.trim();
            if token.is_empty() {
                return None;
            }
            let last_segment = token
                .rsplit("::")
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(token);
            if last_segment.is_empty() {
                return None;
            }
            // Validate it's a plausible Rust identifier (ASCII, starts with
            // non-digit). Non-ASCII / digits-only tokens are skipped rather
            // than recorded, keeping the heuristic conservative.
            let mut chars = last_segment.chars();
            let first = chars.next()?;
            if !(first.is_ascii_alphabetic() || first == '_') {
                return None;
            }
            if !last_segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return None;
            }
            Some(last_segment.to_string())
        })
        .collect()
}

/// Exact `cfg(test)` attribute text. One `cfg` group whose body is `test`.
///
/// Accepts an optional `#[` `]` wrapper and whitespace around `cfg` and the
/// body. Nested or combined predicates (`not`, `all`, `any`, `feature`) are
/// not exact.
pub(crate) fn cfg_attr_is_exact_test(attr: &str) -> bool {
    let trimmed = attr.trim();
    let inner = if trimmed.starts_with("#[") && trimmed.ends_with(']') {
        trimmed[2..trimmed.len() - 1].trim()
    } else {
        trimmed
    };
    let Some(after_cfg) = inner.strip_prefix("cfg") else {
        return false;
    };
    let rest = after_cfg.trim_start();
    if rest.len() < 2 || !rest.starts_with('(') || !rest.ends_with(')') {
        return false;
    }
    let body = &rest[1..rest.len() - 1];
    body.trim() == "test"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(name, is_public, is_exported)` of every symbol of `content`.
    fn visibility(content: &str) -> Vec<(String, bool, bool)> {
        let symbols = extract_symbols(content).unwrap().unwrap();
        symbols
            .iter()
            .map(|s| (s.name.clone(), s.is_public, s.is_exported()))
            .collect()
    }

    #[test]
    fn a_narrower_modifier_is_public_but_not_exported() {
        for modifier in [
            "pub(crate)",
            "pub (crate)",
            "pub(super)",
            "pub(self)",
            "pub(in crate::a)",
        ] {
            for item in [
                "fn x() {}",
                "struct x;",
                "enum x {}",
                "trait x {}",
                "type x = u8;",
                "mod x {}",
                "use a::x;",
            ] {
                let content = format!("{modifier} {item}");
                assert_eq!(
                    visibility(&content),
                    [("x".to_string(), true, false)],
                    "{content}"
                );
            }
        }
        assert_eq!(visibility("pub fn x() {}"), [("x".to_string(), true, true)]);
        assert_eq!(visibility("pub use a::x;"), [("x".to_string(), true, true)]);
        assert_eq!(visibility("fn x() {}"), [("x".to_string(), false, false)]);
    }

    #[test]
    fn the_visibility_of_a_member_is_not_that_of_its_item() {
        for content in [
            "pub struct x { pub(crate) a: u8, pub(super) b: u8 }",
            "pub struct x(pub(crate) u8);",
        ] {
            assert_eq!(
                visibility(content),
                [("x".to_string(), true, true)],
                "{content}"
            );
        }
        let found = visibility("pub mod outer { pub(crate) fn inner() {} }");
        assert!(
            found.contains(&("outer".to_string(), true, true)),
            "{found:?}"
        );
        assert!(
            found.contains(&("inner".to_string(), true, false)),
            "{found:?}"
        );
    }

    /// Twins of one name are different items, also when they have a `cfg`.
    #[test]
    fn every_item_keeps_its_own_visibility() {
        for (content, first, second) in [
            (
                "#[cfg(unix)]\npub fn f() {}\n#[cfg(windows)]\npub(crate) fn f() {}",
                true,
                false,
            ),
            (
                "#[cfg(test)]\npub fn f() {}\n#[cfg(not(test))]\npub(crate) fn f() {}",
                true,
                false,
            ),
        ] {
            let found: Vec<bool> = visibility(content).into_iter().map(|v| v.2).collect();
            assert_eq!(found, [first, second], "{content}");
        }
        let found = visibility("mod a { pub fn f() {} }\nmod b { pub(crate) fn f() {} }");
        for exported in [true, false] {
            assert!(
                found.contains(&("f".to_string(), true, exported)),
                "{found:?}"
            );
        }
    }

    #[test]
    fn test_parse_derive_traits_basic() {
        let got = parse_derive_traits("#[derive(Serialize, Deserialize, Debug)]");
        let mut want = vec!["Serialize", "Deserialize", "Debug"];
        want.sort();
        let mut got_sorted = got.clone();
        got_sorted.sort();
        assert_eq!(got_sorted, want);
    }

    #[test]
    fn test_parse_derive_traits_single() {
        let got = parse_derive_traits("#[derive(Debug)]");
        assert_eq!(got, vec!["Debug"]);
    }

    #[test]
    fn test_parse_derive_traits_path_qualified_takes_last_segment() {
        let got = parse_derive_traits("#[derive(serde::Serialize, serde::Deserialize)]");
        let mut want = vec!["Serialize", "Deserialize"];
        want.sort();
        let mut got_sorted = got.clone();
        got_sorted.sort();
        assert_eq!(got_sorted, want);
    }

    #[test]
    fn test_parse_derive_traits_no_derive() {
        assert!(parse_derive_traits("#[cfg(feature = \"x\")]").is_empty());
        assert!(parse_derive_traits("// comment").is_empty());
    }

    #[test]
    fn test_parse_derive_traits_tolerates_whitespace() {
        let got = parse_derive_traits("#[derive( Serialize ,  Debug  )]");
        let mut want = vec!["Serialize", "Debug"];
        want.sort();
        let mut got_sorted = got.clone();
        got_sorted.sort();
        assert_eq!(got_sorted, want);
    }

    #[test]
    fn test_extract_symbols_captures_derived_traits_on_struct() {
        let content = r#"
            #[derive(Serialize, Deserialize, Debug)]
            pub struct User {
                name: String,
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let user = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Struct && s.name == "User")
            .expect("User struct should be extracted");
        let derived = user
            .metadata
            .get("derived_traits")
            .expect("derived_traits metadata should be set");
        // Sort assertion: stored as sorted, deduped, comma-joined.
        assert_eq!(derived, "Debug,Deserialize,Serialize");
    }

    #[test]
    fn test_extract_symbols_captures_derived_traits_on_enum() {
        let content = r#"
            #[derive(Debug, Clone, Copy)]
            enum Shape {
                Circle,
                Square,
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let shape = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Enum && s.name == "Shape")
            .expect("Shape enum should be extracted");
        let derived = shape
            .metadata
            .get("derived_traits")
            .expect("derived_traits metadata should be set");
        assert_eq!(derived, "Clone,Copy,Debug");
    }

    #[test]
    fn test_extract_symbols_unions_multiple_derive_attrs() {
        let content = r#"
            #[derive(Debug)]
            #[derive(Serialize, Deserialize)]
            struct Packet {
                id: u64,
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let packet = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Struct && s.name == "Packet")
            .expect("Packet struct should be extracted");
        let derived = packet.metadata.get("derived_traits").unwrap();
        assert_eq!(derived, "Debug,Deserialize,Serialize");
    }

    #[test]
    fn test_extract_symbols_no_derived_traits_key_without_derive() {
        let content = r#"
            struct Plain {
                x: i32,
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let plain = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Struct && s.name == "Plain")
            .expect("Plain struct should be extracted");
        assert!(
            !plain.metadata.contains_key("derived_traits"),
            "derived_traits must NOT be set when there is no #[derive(...)]"
        );
    }

    #[test]
    fn test_parse_derive_traits_empty_yields_no_key() {
        // `#[derive()]` with no traits returns an empty vec; the extractor
        // only writes the `derived_traits` metadata key when non-empty, so
        // pinning this keeps the "no key set" invariant locked.
        let got = parse_derive_traits("#[derive()]");
        assert!(got.is_empty(), "empty derive must yield no traits");
    }

    #[test]
    fn test_parse_derive_traits_mixed_path_qualified_and_plain_sorted() {
        // Mixed path-qualified + plain traits: path-qualified takes the last
        // `::` segment, plain passes through. Result is sorted/deduped by the
        // caller, so we assert the sorted set here.
        let got = parse_derive_traits("#[derive(serde::Serialize, Clone)]");
        let mut got_sorted = got.clone();
        got_sorted.sort();
        assert_eq!(got_sorted, vec!["Clone", "Serialize"]);
    }

    #[test]
    fn test_extract_symbols_path_qualified_derive_captures_last_segment() {
        let content = r#"
            #[derive(serde::Serialize, serde::Deserialize)]
            struct Doc {
                title: String,
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let doc = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Struct && s.name == "Doc")
            .expect("Doc struct should be extracted");
        let derived = doc.metadata.get("derived_traits").unwrap();
        assert_eq!(derived, "Deserialize,Serialize");
    }

    #[test]
    fn test_extract_symbols_captures_cfg_attr_gated_derive() {
        // DX4 (codex Finding 2): `derive(...)` nested inside
        // `#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]`
        // must be captured. The trait list is sorted/deduped by the
        // extractor, so we assert the canonical form.
        let content = r#"
            #[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
            struct Config {
                name: String,
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let config = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Struct && s.name == "Config")
            .expect("Config struct should be extracted");
        let derived = config
            .metadata
            .get("derived_traits")
            .expect("derived_traits metadata should be set from cfg_attr-gated derive");
        assert_eq!(derived, "Deserialize,Serialize");
    }

    #[test]
    fn test_extract_symbols_cfg_attr_without_derive_sets_no_derived_traits() {
        // DX4 (codex Finding 2): a `cfg_attr` (or `cfg`) attribute with no
        // `derive(...)` must NOT set `derived_traits`. The trigger requires
        // both `cfg_attr` AND `derive(`, so this must stay inert.
        let content = r#"
            #[cfg_attr(feature = "serde", ignore)]
            struct MaybeConfig {
                name: String,
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let config = symbols
            .iter()
            .find(|s| s.kind == SymbolKind::Struct && s.name == "MaybeConfig")
            .expect("MaybeConfig struct should be extracted");
        assert!(
            !config.metadata.contains_key("derived_traits"),
            "cfg_attr without derive(...) must not set derived_traits"
        );
    }

    #[test]
    fn extracts_function_signature_metadata() {
        let content = r#"
            pub fn greet(name: String, age: u32) -> bool {
                true
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let greet = symbols
            .iter()
            .find(|s| s.name == "greet" && s.kind == SymbolKind::Function)
            .expect("greet");
        let sig = greet.metadata.get("signature").expect("signature");
        let shape = greet
            .metadata
            .get("signatureShape")
            .expect("signatureShape");
        assert!(sig.contains("name: String"), "readable: {sig}");
        assert!(sig.contains("age: u32"), "readable: {sig}");
        assert!(sig.contains("-> bool"), "readable: {sig}");
        assert!(
            !shape.contains("name") && !shape.contains("age"),
            "shape excludes names: {shape}"
        );
        assert!(shape.contains("params=String,u32"), "shape: {shape}");
        assert!(shape.contains("ret=bool"), "shape: {shape}");
    }

    #[test]
    fn async_fn_changes_signature_shape() {
        let sync_src = "fn foo() {}";
        let async_src = "async fn foo() {}";
        let sync_sym = extract_symbols(sync_src).unwrap().unwrap();
        let async_sym = extract_symbols(async_src).unwrap().unwrap();
        let s_shape = sync_sym
            .iter()
            .find(|s| s.name == "foo")
            .and_then(|s| s.metadata.get("signatureShape"))
            .expect("sync shape");
        let a_shape = async_sym
            .iter()
            .find(|s| s.name == "foo")
            .and_then(|s| s.metadata.get("signatureShape"))
            .expect("async shape");
        assert_ne!(s_shape, a_shape, "async must move shape");
        assert!(a_shape.contains("async"), "async shape: {a_shape}");
    }

    #[test]
    fn trait_method_signature_item_is_indexed() {
        let content = r#"
            pub trait Reader {
                fn read(&self, buf: &mut [u8]) -> Result<usize, std::io::Error>;
                fn name(&self) -> &str;
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let read = symbols
            .iter()
            .find(|s| s.name == "read" && s.kind == SymbolKind::Method)
            .expect("trait method read must be indexed as Method");
        assert_eq!(read.qualified_name.as_deref(), Some("Reader.read"));
        assert!(
            read.metadata.contains_key("signature"),
            "trait method must carry signature metadata"
        );
        assert!(
            read.metadata.contains_key("signatureShape"),
            "trait method must carry signatureShape"
        );
        let name_m = symbols
            .iter()
            .find(|s| s.name == "name" && s.kind == SymbolKind::Method)
            .expect("trait method name");
        assert_eq!(name_m.qualified_name.as_deref(), Some("Reader.name"));
    }

    #[test]
    fn signature_hash_non_null_via_project_symbol() {
        use crate::index::types::symbol_to_project_symbol;
        let content = "pub fn add(a: i32, b: i32) -> i32 { a + b }";
        let symbols = extract_symbols(content).unwrap().unwrap();
        let add = symbols.iter().find(|s| s.name == "add").expect("add");
        let ps = symbol_to_project_symbol(add, 1, "now");
        assert!(
            ps.signature_hash.is_some(),
            "Rust function must yield non-null signature_hash"
        );
    }

    #[test]
    fn impl_methods_are_qualified_by_type_name() {
        let content = r#"
            struct Foo;
            struct Bar;
            impl Foo {
                fn new() -> Self { Foo }
            }
            impl Bar {
                fn new() -> Self { Bar }
            }
            impl std::fmt::Display for Foo {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    Ok(())
                }
            }
            fn free_new() {}
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let foo_new = symbols
            .iter()
            .find(|s| s.name == "new" && s.qualified_name.as_deref() == Some("Foo.new"))
            .expect("Foo.new must be qualified");
        let bar_new = symbols
            .iter()
            .find(|s| s.name == "new" && s.qualified_name.as_deref() == Some("Bar.new"))
            .expect("Bar.new must be qualified");
        assert!(foo_new.metadata.contains_key("signatureShape"));
        assert!(bar_new.metadata.contains_key("signatureShape"));
        // Trait impl uses the `type` field (Foo), not the trait name (Display).
        let fmt = symbols
            .iter()
            .find(|s| s.name == "fmt")
            .expect("fmt method");
        assert_eq!(fmt.qualified_name.as_deref(), Some("Foo.fmt"));
        assert_eq!(fmt.kind, SymbolKind::Function);
        assert_eq!(
            fmt.metadata.get("impl_trait").map(String::as_str),
            Some("Display")
        );
        assert!(!foo_new.metadata.contains_key("impl_trait"));
        // Free functions stay unqualified.
        let free = symbols
            .iter()
            .find(|s| s.name == "free_new")
            .expect("free_new");
        assert_eq!(free.qualified_name, None);
        assert!(!free.metadata.contains_key("impl_trait"));
    }

    #[test]
    fn impl_trait_metadata_plain_scoped_generic_nested_and_negative() {
        let content = r#"
            struct Bar;
            trait Foo { fn analyze(&self); }
            impl Foo for Bar {
                fn analyze(&self) {}
            }
            impl std::fmt::Display for Bar {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) }
            }
            impl From<u8> for Bar {
                fn from(v: u8) -> Self { let _ = v; Bar }
            }
            impl Bar {
                fn inherent(&self) {
                    fn helper() {}
                    helper();
                }
            }
            trait Baz { fn unused(&self); }
            impl !Baz for Bar {}
            trait Q { fn name(&self); }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let analyze = symbols
            .iter()
            .find(|s| s.name == "analyze" && s.qualified_name.as_deref() == Some("Bar.analyze"))
            .expect("Bar.analyze");
        assert_eq!(analyze.kind, SymbolKind::Function);
        assert_eq!(
            analyze.metadata.get("impl_trait").map(String::as_str),
            Some("Foo")
        );
        let fmt = symbols.iter().find(|s| s.name == "fmt").expect("fmt");
        assert_eq!(
            fmt.metadata.get("impl_trait").map(String::as_str),
            Some("Display")
        );
        let from = symbols.iter().find(|s| s.name == "from").expect("from");
        assert_eq!(
            from.metadata.get("impl_trait").map(String::as_str),
            Some("From")
        );
        let inherent = symbols
            .iter()
            .find(|s| s.name == "inherent")
            .expect("inherent");
        assert!(!inherent.metadata.contains_key("impl_trait"));
        let helper = symbols.iter().find(|s| s.name == "helper").expect("helper");
        assert!(!helper.metadata.contains_key("impl_trait"));
        let decl = symbols
            .iter()
            .find(|s| s.name == "name" && s.qualified_name.as_deref() == Some("Q.name"))
            .expect("trait decl name");
        assert!(!decl.metadata.contains_key("impl_trait"));
    }

    /// Codex R2 P3: trait default methods (`function_item` inside trait) get
    /// Trait.method qualification and Method kind.
    #[test]
    fn trait_default_method_with_body_is_qualified() {
        let content = r#"
            pub trait Reader {
                fn read(&self) -> usize { 0 }
                fn name(&self) -> &str;
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let read = symbols
            .iter()
            .find(|s| s.name == "read")
            .expect("trait default read");
        assert_eq!(read.kind, SymbolKind::Method);
        assert_eq!(read.qualified_name.as_deref(), Some("Reader.read"));
        assert!(read.metadata.contains_key("signatureShape"));
        let name_m = symbols
            .iter()
            .find(|s| s.name == "name" && s.kind == SymbolKind::Method)
            .expect("signature-only name");
        assert_eq!(name_m.qualified_name.as_deref(), Some("Reader.name"));
    }

    /// Codex 0088 P2: nested local `fn` inside an impl method must NOT be
    /// qualified as `TypeName.helper` (only direct impl methods qualify).
    #[test]
    fn nested_local_fn_inside_impl_method_is_not_qualified() {
        let content = r#"
            struct Foo;
            impl Foo {
                fn bar(&self) {
                    fn helper(x: u32) -> u32 { x }
                    let _ = helper(1);
                }
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let bar = symbols
            .iter()
            .find(|s| s.name == "bar")
            .expect("impl method bar");
        assert_eq!(bar.qualified_name.as_deref(), Some("Foo.bar"));
        let helper = symbols
            .iter()
            .find(|s| s.name == "helper")
            .expect("nested local helper must still be indexed");
        assert_eq!(
            helper.qualified_name, None,
            "nested local fn must not be Foo.helper; got {:?}",
            helper.qualified_name
        );
        // Still gets signature metadata for its own shape.
        assert!(helper.metadata.contains_key("signatureShape"));
    }

    /// Phase 0 P1/P3: confirm field names against the pinned tree-sitter-rust grammar.
    #[test]
    fn phase0_rust_definition_node_fields() {
        let content = r#"
            async fn foo(a: u32) -> u64 { a as u64 }
            trait T { fn bar(&self) -> i32; }
        "#;
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(content, None).unwrap();
        let root = tree.root_node();

        fn find_kind<'a>(node: tree_sitter::Node<'a>, kind: &str) -> Option<tree_sitter::Node<'a>> {
            if node.kind() == kind {
                return Some(node);
            }
            let mut c = node.walk();
            for child in node.children(&mut c) {
                if let Some(found) = find_kind(child, kind) {
                    return Some(found);
                }
            }
            None
        }

        let fi = find_kind(root, "function_item").expect("function_item");
        assert!(
            fi.child_by_field_name("parameters").is_some(),
            "function_item.parameters"
        );
        assert!(
            fi.child_by_field_name("return_type").is_some(),
            "function_item.return_type"
        );
        // function_modifiers may be a field or a child node depending on grammar layout
        let has_async = {
            let mut c = fi.walk();
            fi.children(&mut c).any(|ch| {
                ch.kind() == "function_modifiers"
                    || ch.kind() == "async"
                    || ch
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .contains("async")
            })
        };
        assert!(has_async, "async modifier present on function_item");

        let fsi = find_kind(root, "function_signature_item").expect("function_signature_item");
        assert!(
            fsi.child_by_field_name("parameters").is_some(),
            "function_signature_item.parameters"
        );
        assert!(
            fsi.child_by_field_name("return_type").is_some(),
            "function_signature_item.return_type"
        );
    }

    #[test]
    fn test_extract_rust_attr_path_before_paren() {
        assert_eq!(extract_rust_attr_path("#[test]"), "test");
        assert_eq!(extract_rust_attr_path("#[tokio::test]"), "tokio::test");
        assert_eq!(
            extract_rust_attr_path("#[tokio::test(flavor = \"multi_thread\")]"),
            "tokio::test"
        );
        assert_eq!(extract_rust_attr_path("#[rstest(case(1))]"), "rstest");
        assert_eq!(extract_rust_attr_path("#[test_case(1)]"), "test_case");
        assert_eq!(extract_rust_attr_path("#[cfg(test)]"), "cfg");
    }

    #[test]
    fn test_extract_symbols_plain_test_attr_sets_test_metadata() {
        let content = r#"
            #[test]
            fn foo() {}
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let foo = symbols
            .iter()
            .find(|s| s.name == "foo" && s.kind == SymbolKind::Function)
            .expect("foo");
        assert_eq!(foo.metadata.get("test").map(String::as_str), Some("true"));
    }

    #[test]
    fn test_extract_symbols_tokio_test_with_args_sets_test_metadata() {
        let content = r#"
            #[tokio::test(flavor = "multi_thread")]
            async fn bar() {}
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let bar = symbols
            .iter()
            .find(|s| s.name == "bar" && s.kind == SymbolKind::Function)
            .expect("bar");
        assert_eq!(bar.metadata.get("test").map(String::as_str), Some("true"));
    }

    #[test]
    fn test_extract_symbols_rstest_with_args_sets_test_metadata() {
        let content = r#"
            #[rstest(case(1))]
            fn baz() {}
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let baz = symbols
            .iter()
            .find(|s| s.name == "baz" && s.kind == SymbolKind::Function)
            .expect("baz");
        assert_eq!(baz.metadata.get("test").map(String::as_str), Some("true"));
    }

    #[test]
    fn test_extract_symbols_test_case_attr_is_not_a_test() {
        let content = r#"
            #[test_case(1)]
            fn qux() {}
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let qux = symbols
            .iter()
            .find(|s| s.name == "qux" && s.kind == SymbolKind::Function)
            .expect("qux");
        assert!(
            !qux.metadata.contains_key("test"),
            "#[test_case] path is test_case, not a test; metadata={:?}",
            qux.metadata
        );
    }

    #[test]
    fn test_extract_symbols_unattributed_helper_in_cfg_test_mod_is_not_a_test() {
        let content = r#"
            #[cfg(test)]
            mod tests {
                fn helper() {}
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let helper = symbols
            .iter()
            .find(|s| s.name == "helper" && s.kind == SymbolKind::Function)
            .expect("helper");
        assert!(
            !helper.metadata.contains_key("test"),
            "unattributed helper must not get test metadata; metadata={:?}",
            helper.metadata
        );
        let tests_mod = symbols
            .iter()
            .find(|s| s.name == "tests" && s.kind == SymbolKind::Module)
            .expect("tests mod");
        assert!(
            !tests_mod.metadata.contains_key("test"),
            "#[cfg(test)] on a mod is not a test function; metadata={:?}",
            tests_mod.metadata
        );
    }

    #[test]
    fn cfg_attr_is_exact_test_accepts_plain_and_whitespace() {
        for text in ["#[cfg(test)]", "#[cfg( test )]", "cfg(test)"] {
            assert!(cfg_attr_is_exact_test(text), "{text}");
        }
        for text in [
            "#[cfg(not(test))]",
            "#[cfg(all(test))]",
            "#[cfg(feature = \"test\")]",
            "#[cfg(test_mode)]",
            "#[test]",
            "",
        ] {
            assert!(!cfg_attr_is_exact_test(text), "{text}");
        }
    }

    #[test]
    fn cfg_test_mod_stores_cfg_and_helper_does_not() {
        let content = r#"
            #[cfg(test)]
            mod tests {
                fn helper() {}
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let helper = symbols
            .iter()
            .find(|s| s.name == "helper" && s.kind == SymbolKind::Function)
            .expect("helper");
        assert!(!helper.metadata.contains_key("test"));
        assert!(!helper.metadata.contains_key("cfg"));
        let tests_mod = symbols
            .iter()
            .find(|s| s.name == "tests" && s.kind == SymbolKind::Module)
            .expect("tests mod");
        assert!(!tests_mod.metadata.contains_key("test"));
        let cfg = tests_mod.metadata.get("cfg").map(String::as_str);
        assert!(
            cfg.is_some_and(cfg_attr_is_exact_test),
            "module cfg={cfg:?}"
        );
        let (helper_start, helper_end) = (helper.byte_start.unwrap(), helper.byte_end.unwrap());
        let (mod_start, mod_end) = (tests_mod.byte_start.unwrap(), tests_mod.byte_end.unwrap());
        assert!(helper_start >= mod_start && helper_end <= mod_end);
        assert!(helper_start != mod_start || helper_end != mod_end);
    }

    fn bytes_strictly_inside(inner: &Symbol, outer: &Symbol) -> bool {
        match (
            inner.byte_start,
            inner.byte_end,
            outer.byte_start,
            outer.byte_end,
        ) {
            (Some(start), Some(end), Some(outer_start), Some(outer_end)) => {
                start >= outer_start
                    && end <= outer_end
                    && (start != outer_start || end != outer_end)
            }
            _ => false,
        }
    }

    fn enclosed_named<'a>(symbols: &'a [Symbol], name: &str, container: &Symbol) -> &'a Symbol {
        symbols
            .iter()
            .find(|symbol| symbol.name == name && bytes_strictly_inside(symbol, container))
            .unwrap_or_else(|| panic!("{name} inside {}", container.name))
    }

    fn assert_exact_cfg(symbol: &Symbol) {
        let cfg = symbol.metadata.get("cfg").map(String::as_str);
        assert!(cfg.is_some_and(cfg_attr_is_exact_test), "cfg={cfg:?}");
    }

    #[test]
    fn stacked_cfg_exact_test_wins_over_feature() {
        let content = r#"
            #[cfg(feature = "expensive")]
            #[cfg(test)]
            mod tests {
                fn helper() {}
            }

            #[cfg(test)]
            #[cfg(feature = "expensive")]
            mod tests {
                fn helper() {}
            }

            #[cfg(feature = "expensive")]
            #[cfg(test)]
            impl Widget {
                fn helper() {}
            }

            #[cfg(feature = "expensive")]
            // note
            #[allow(dead_code)]
            #[cfg(test)]
            mod tests {
                fn helper() {}
            }

            #[cfg(feature = "x")]
            #[cfg(test)]
            fn helper() {}

            #[cfg(feature = "expensive")]
            #[cfg(test)]
            mod tests {
                mod inner {
                    fn deeper() {}
                }
            }

            #[derive(Debug)]
            #[cfg(feature = "expensive")]
            #[cfg(test)]
            struct OnlyTests;

            #[cfg(feature = "expensive")]
            #[cfg(feature = "other")]
            mod later {}
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let mut test_mods: Vec<&Symbol> = symbols
            .iter()
            .filter(|symbol| symbol.name == "tests" && symbol.kind == SymbolKind::Module)
            .collect();
        test_mods.sort_by_key(|symbol| symbol.byte_start);
        assert_eq!(test_mods.len(), 4, "test mods={test_mods:?}");
        let feature_above = test_mods[0];
        let test_above = test_mods[1];
        let commented = test_mods[2];
        let nested = test_mods[3];

        assert_exact_cfg(feature_above);
        let feature_helper = enclosed_named(&symbols, "helper", feature_above);
        assert!(!feature_helper.metadata.contains_key("cfg"));
        assert_eq!(feature_helper.kind, SymbolKind::Function);

        assert_exact_cfg(test_above);
        let test_helper = enclosed_named(&symbols, "helper", test_above);
        assert!(!test_helper.metadata.contains_key("cfg"));

        let widget = symbols
            .iter()
            .find(|symbol| symbol.name == "Widget" && symbol.kind == SymbolKind::Type)
            .expect("Widget");
        assert_exact_cfg(widget);
        let method = enclosed_named(&symbols, "helper", widget);
        assert!(!method.metadata.contains_key("cfg"));
        assert_eq!(method.kind, SymbolKind::Function);

        assert_exact_cfg(commented);
        let commented_helper = enclosed_named(&symbols, "helper", commented);
        assert!(!commented_helper.metadata.contains_key("cfg"));

        let private_helper = symbols
            .iter()
            .find(|symbol| {
                symbol.name == "helper"
                    && symbol.kind == SymbolKind::Function
                    && !bytes_strictly_inside(symbol, feature_above)
                    && !bytes_strictly_inside(symbol, test_above)
                    && !bytes_strictly_inside(symbol, commented)
                    && !bytes_strictly_inside(symbol, nested)
                    && !bytes_strictly_inside(symbol, widget)
            })
            .expect("private helper");
        assert_exact_cfg(private_helper);
        assert!(!private_helper.is_public);

        assert_exact_cfg(nested);
        let inner = enclosed_named(&symbols, "inner", nested);
        assert_eq!(inner.kind, SymbolKind::Module);
        assert!(!inner.metadata.contains_key("cfg"));
        let deeper = enclosed_named(&symbols, "deeper", nested);
        assert!(!deeper.metadata.contains_key("cfg"));
        assert_eq!(deeper.kind, SymbolKind::Function);
        assert!(bytes_strictly_inside(deeper, inner));

        let only_tests = symbols
            .iter()
            .find(|symbol| symbol.name == "OnlyTests" && symbol.kind == SymbolKind::Struct)
            .expect("OnlyTests");
        assert_exact_cfg(only_tests);
        let derived = only_tests
            .metadata
            .get("derived_traits")
            .map(String::as_str);
        assert!(
            derived.is_some_and(|traits| traits.split(',').any(|trait_name| trait_name == "Debug")),
            "derived={derived:?}"
        );

        let later = symbols
            .iter()
            .find(|symbol| symbol.name == "later" && symbol.kind == SymbolKind::Module)
            .expect("later");
        let later_cfg = later.metadata.get("cfg").map(String::as_str);
        assert!(
            later_cfg.is_some_and(|cfg| cfg.contains("expensive") && !cfg.contains("other")),
            "later cfg={later_cfg:?}"
        );
        assert!(!later_cfg.is_some_and(cfg_attr_is_exact_test));
    }

    #[test]
    fn stacked_cfg_non_exact_predicates_stay_feature_order() {
        let content = r#"
            #[cfg(feature = "expensive")]
            #[cfg(feature = "other")]
            mod tests {}

            #[cfg(not(test))]
            #[cfg(feature = "expensive")]
            fn not_above() {}

            #[cfg(feature = "expensive")]
            #[cfg(not(test))]
            fn feature_above_not() {}

            #[cfg(all(test))]
            #[cfg(feature = "expensive")]
            fn all_above() {}

            #[cfg(feature = "x")]
            mod tests {
                #[cfg(test)]
                fn helper() {}
                fn prod() {}
            }
        "#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let mut test_mods: Vec<&Symbol> = symbols
            .iter()
            .filter(|symbol| symbol.name == "tests" && symbol.kind == SymbolKind::Module)
            .collect();
        test_mods.sort_by_key(|symbol| symbol.byte_start);
        assert_eq!(test_mods.len(), 2);
        let feature_pair = test_mods[0];
        let feature_cfg = feature_pair.metadata.get("cfg").map(String::as_str);
        assert!(
            feature_cfg.is_some_and(|cfg| cfg.contains("expensive") && !cfg.contains("other")),
            "feature pair cfg={feature_cfg:?}"
        );
        assert!(!feature_cfg.is_some_and(cfg_attr_is_exact_test));

        let not_above = symbols
            .iter()
            .find(|symbol| symbol.name == "not_above")
            .expect("not_above");
        let not_cfg = not_above.metadata.get("cfg").map(String::as_str);
        assert!(
            not_cfg.is_some_and(|cfg| cfg.contains("not(test)")),
            "not_above cfg={not_cfg:?}"
        );
        assert!(!not_cfg.is_some_and(cfg_attr_is_exact_test));

        let feature_above_not = symbols
            .iter()
            .find(|symbol| symbol.name == "feature_above_not")
            .expect("feature_above_not");
        let reverse_cfg = feature_above_not.metadata.get("cfg").map(String::as_str);
        assert!(
            reverse_cfg.is_some_and(|cfg| cfg.contains("expensive") && !cfg.contains("not(test)")),
            "reverse cfg={reverse_cfg:?}"
        );
        assert!(!reverse_cfg.is_some_and(cfg_attr_is_exact_test));

        let all_above = symbols
            .iter()
            .find(|symbol| symbol.name == "all_above")
            .expect("all_above");
        let all_cfg = all_above.metadata.get("cfg").map(String::as_str);
        assert!(
            all_cfg.is_some_and(|cfg| cfg.contains("all(test)")),
            "all cfg={all_cfg:?}"
        );
        assert!(!all_cfg.is_some_and(cfg_attr_is_exact_test));

        let gated_mod = test_mods[1];
        let gated_cfg = gated_mod.metadata.get("cfg").map(String::as_str);
        assert!(
            gated_cfg.is_some_and(|cfg| cfg.contains("feature = \"x\"")),
            "gated mod cfg={gated_cfg:?}"
        );
        assert!(!gated_cfg.is_some_and(cfg_attr_is_exact_test));
        let helper = enclosed_named(&symbols, "helper", gated_mod);
        assert_exact_cfg(helper);
        let prod = enclosed_named(&symbols, "prod", gated_mod);
        assert!(!prod.metadata.contains_key("cfg"));
    }
}
