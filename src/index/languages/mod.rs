pub mod cpp;
pub mod go;
pub mod java;
pub mod python;
pub mod rust;
pub mod types;
pub mod typescript;

pub use self::types::Language;
use crate::index::call_graph::CallEdge;
use crate::index::data_models::ExtractedModel;
use crate::index::observability::{ErrorHandlingPattern, LoggingPattern, TelemetryPattern};
use crate::index::routes::{ExtractedRoute, FileRoutes};
use crate::index::symbols::Symbol;
use miette::Result;
use std::path::Path;

/// C/C++ extensions sharing `Language::Cpp` / tree-sitter-cpp (D2).
const CPP_EXTS: &[&str] = &["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx", "h++"];

fn is_cpp_ext(ext: &str) -> bool {
    CPP_EXTS.contains(&ext)
}

pub fn parse_symbols(path: &Path, content: &str) -> Result<Option<Vec<Symbol>>> {
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");

    match extension {
        "rs" => rust::extract_symbols(content),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            typescript::extract_symbols(content, Some(path))
        }
        "py" => python::extract_symbols(content),
        "go" => go::extract_symbols(content),
        "java" => java::extract_symbols(content),
        ext if is_cpp_ext(ext) => cpp::extract_symbols(content),
        _ => Ok(None),
    }
}

/// `symbols` of `content` with one symbol for each name of a Rust `pub use`
/// instead of one for the declaration. Both sides of a comparison need it; the
/// index keeps the declaration.
pub(crate) fn split_reexports(path: &Path, content: &str, symbols: Vec<Symbol>) -> Vec<Symbol> {
    // Some declarations, such as `pub use super::*`, have no symbol yet.
    if path.extension().is_none_or(|e| e != "rs") || !content.contains("use") {
        return symbols;
    }
    match syntax_facts(path, content) {
        Some(facts) => rust::reexports::split(symbols, &facts.reexports),
        None => symbols,
    }
}

/// Whether `node` is an item or a statement and nothing more. An attribute in
/// front of a field or an argument belongs to more than the node after it.
fn is_whole_rust_item(node: tree_sitter::Node, content: &str) -> bool {
    match node.kind() {
        "use_declaration"
        | "let_declaration"
        | "extern_crate_declaration"
        | "macro_definition"
        | "macro_invocation" => true,
        // After a braced macro or block the grammar reads on: `m! { .. }` and
        // `*x = 1;` in the next line are one statement to it, but two to Rust.
        "expression_statement" => {
            node.named_child(0)
                .is_some_and(|child| matches!(child.kind(), "macro_invocation" | "block"))
                || content
                    .get(node.byte_range())
                    .is_some_and(|text| !text.contains('{'))
        }
        kind => kind.ends_with("_item"),
    }
}

/// Byte ranges of every function of a Rust, script or Python file, also of
/// those that are no symbol, such as a callback or a closure (0798). `None`
/// when the file cannot be parsed.
pub(crate) fn function_spans(path: &Path, content: &str) -> Option<Vec<(usize, usize)>> {
    let (language, kinds) = function_grammar(path)?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).ok()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content).ok()?;
    let mut spans = Vec::new();
    let mut cursor = tree.walk();
    // Without recursion: a tree can nest deeper than the stack.
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        if kinds.contains(&node.kind()) {
            spans.push((node.start_byte(), node.end_byte()));
        }
        nodes.extend(node.children(&mut cursor));
    }
    Some(spans)
}

/// The grammar of a Rust, script or Python file and the kinds of its nodes that
/// are functions. `None` for another file.
pub(crate) fn function_grammar(
    path: &Path,
) -> Option<(tree_sitter::Language, &'static [&'static str])> {
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let found: (tree_sitter::Language, &'static [&'static str]) = match extension {
        "rs" => (
            tree_sitter_rust::LANGUAGE.into(),
            &["function_item", "closure_expression"],
        ),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => (
            typescript::select_ts_language(Some(path)),
            &[
                "function_declaration",
                "function_expression",
                "generator_function",
                "generator_function_declaration",
                "arrow_function",
                "method_definition",
            ],
        ),
        "py" => (
            tree_sitter_python::LANGUAGE.into(),
            &["function_definition", "lambda"],
        ),
        _ => return None,
    };
    Some(found)
}

/// What the grammar says about a source text.
pub(crate) struct SyntaxFacts {
    pub has_errors: bool,
    /// Byte ranges of all comments.
    pub comments: Vec<std::ops::Range<usize>>,
    /// Byte ranges of the outermost string literals, in source order.
    pub strings: Vec<std::ops::Range<usize>>,
    /// Where the text in front of a node begins (attributes, decorators and
    /// wrapping nodes such as `export`), keyed by the node's byte range.
    pub fronts: std::collections::HashMap<(usize, usize), usize>,
    /// Byte ranges of the Rust items and statements with an exact `#[cfg(test)]`
    /// of their own, from their first attribute on.
    pub tests: Vec<std::ops::Range<usize>>,
    /// The Rust `pub use` declarations with their names.
    pub reexports: Vec<rust::reexports::Reexport>,
}

/// `None` for a language that is not supported or cannot be parsed at all.
pub(crate) fn syntax_facts(path: &Path, content: &str) -> Option<SyntaxFacts> {
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let language: tree_sitter::Language = match extension {
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            typescript::select_ts_language(Some(path))
        }
        "py" => tree_sitter_python::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        ext if is_cpp_ext(ext) => tree_sitter_cpp::LANGUAGE.into(),
        _ => return None,
    };
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).ok()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content).ok()?;

    let mut facts = SyntaxFacts {
        has_errors: tree.root_node().has_error(),
        comments: Vec::new(),
        strings: Vec::new(),
        fronts: std::collections::HashMap::new(),
        tests: Vec::new(),
        reexports: Vec::new(),
    };
    let mut stack = vec![(tree.root_node(), tree.root_node().start_byte())];
    while let Some((node, front)) = stack.pop() {
        let mut cursor = node.walk();
        // Start of the run of attributes or decorators before the next node.
        let mut attributes = None;
        // The nodes of that run. `Node::prev_named_sibling` would search from
        // the root for each declaration.
        let mut run = Vec::new();
        let mut only_tests = false;
        // Only leading parts of `node` came before the current child.
        let mut leading = true;
        for child in node.children(&mut cursor) {
            let kind = child.kind();
            let (start, end) = (child.start_byte(), child.end_byte());
            if kind.ends_with("comment") {
                facts.comments.push(start..end);
                continue;
            }
            if !child.is_named() {
                // The attribute was that of an unnamed node, such as `_`.
                only_tests = false;
                // A group, a body or a second item of a list.
                leading &= !matches!(kind, "(" | "{" | "[" | ",");
                continue;
            }
            if matches!(
                kind,
                "attribute_item" | "attribute_declaration" | "decorator"
            ) {
                attributes.get_or_insert(start);
                only_tests |= kind == "attribute_item"
                    && content
                        .get(start..end)
                        .is_some_and(rust::symbols::cfg_attr_is_exact_test);
                run.push(child);
                stack.push((child, start));
                continue;
            }
            let mut child_front = attributes.take().unwrap_or(start);
            let above = std::mem::take(&mut run);
            if std::mem::take(&mut only_tests) && is_whole_rust_item(child, content) {
                facts.tests.push(child_front..end);
            }
            if kind == "use_declaration" {
                let read = rust::reexports::Reexport::read(child, &above, child_front, content);
                facts.reexports.extend(read);
            }
            if leading && wraps_declaration(node.kind()) {
                child_front = child_front.min(front);
            }
            if child_front < start {
                facts
                    .fronts
                    .entry((start, end))
                    .and_modify(|known| *known = (*known).min(child_front))
                    .or_insert(child_front);
            }
            leading &= is_leading_part(node.kind(), kind);
            if kind.ends_with("string") || kind.ends_with("string_literal") {
                facts.strings.push(start..end);
            }
            stack.push((child, child_front));
        }
    }

    facts.strings.sort_by_key(|range| range.start);
    let mut covered = 0;
    facts.strings.retain(|range| {
        let outermost = range.start >= covered;
        covered = covered.max(range.end);
        outermost
    });
    Some(facts)
}

/// Node kinds that only put something in front of the declaration they hold.
fn wraps_declaration(kind: &str) -> bool {
    matches!(
        kind,
        // TypeScript and JavaScript
        "export_statement"
            | "lexical_declaration"
            | "variable_declaration"
            | "variable_declarator"
            | "public_field_definition"
            | "ambient_declaration"
            // Python
            | "decorated_definition"
            // Go
            | "const_declaration"
            | "var_declaration"
            | "type_declaration"
            // Java
            | "field_declaration"
            | "constant_declaration"
            // C++
            | "template_declaration"
            | "friend_declaration"
            | "linkage_specification"
    )
}

/// Whether a named child of a wrapper may stand before the declaration.
fn is_leading_part(parent: &str, child: &str) -> bool {
    match parent {
        // The name and type of `const X: T = () => ..`.
        "variable_declarator" | "public_field_definition" => true,
        // Modifiers and type of a Java field; a second declarator ends it.
        "field_declaration" | "constant_declaration" => child != "variable_declarator",
        "template_declaration" => matches!(child, "template_parameter_list" | "requires_clause"),
        "linkage_specification" => child == "string_literal",
        _ => false,
    }
}

fn is_script_ext(extension: &str) -> bool {
    Language::from_extension(extension) == Some(Language::TypeScript)
}

pub fn extract_calls(path: &Path, content: &str, symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_calls(path, content, symbols),
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts") => {
            typescript::extract_calls(path, content, symbols)
        }
        Some("py") => python::extract_calls(path, content, symbols),
        Some("go") => go::extract_calls(path, content, symbols),
        Some("java") => java::extract_calls(path, content, symbols),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_calls(path, content, symbols),
        _ => Ok(Vec::new()),
    }
}

pub fn extract_routes(
    path: &Path,
    content: &str,
    symbols: &[Symbol],
) -> Result<Vec<ExtractedRoute>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_routes(content, symbols),
        Some(ext) if is_script_ext(ext) && !typescript::is_minified(path, content) => {
            typescript::extract_routes(path, content, symbols)
        }
        Some("py") => python::extract_routes(content, symbols),
        Some("go") => go::extract_routes(content, symbols),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_routes(content, symbols),
        _ => Ok(Vec::new()),
    }
}

/// [`extract_routes`] with the mounts of routers of other files.
pub fn extract_file_routes(path: &Path, content: &str, symbols: &[Symbol]) -> Result<FileRoutes> {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if is_script_ext(ext) && !typescript::is_minified(path, content) => {
            typescript::extract_file_routes(path, content, symbols)
        }
        Some("py") => python::extract_file_routes(content, symbols),
        Some("rs") => rust::extract_file_routes(content, symbols),
        _ => Ok(FileRoutes {
            routes: extract_routes(path, content, symbols)?,
            mounts: Vec::new(),
        }),
    }
}

pub fn extract_data_models(
    path: &Path,
    content: &str,
    symbols: &[Symbol],
) -> Result<Vec<ExtractedModel>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_data_models(content, &path.to_string_lossy(), symbols),
        Some("ts" | "tsx" | "mts" | "cts") => {
            typescript::extract_data_models(path, content, symbols)
        }
        Some("py") => python::extract_data_models(content, &path.to_string_lossy(), symbols),
        Some("go") => go::extract_data_models(content, &path.to_string_lossy(), symbols),
        Some(ext) if is_cpp_ext(ext) => {
            cpp::extract_data_models(content, &path.to_string_lossy(), symbols)
        }
        _ => Ok(Vec::new()),
    }
}

pub fn extract_logging_patterns(path: &Path, content: &str) -> Result<Vec<LoggingPattern>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_logging_patterns(content),
        Some(ext) if is_script_ext(ext) && !typescript::is_minified(path, content) => {
            typescript::extract_logging_patterns(path, content)
        }
        Some("py") => python::extract_logging_patterns(content),
        Some("go") => go::extract_logging_patterns(content),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_logging_patterns(content),
        _ => Ok(Vec::new()),
    }
}

pub fn extract_error_handling(path: &Path, content: &str) -> Result<Vec<ErrorHandlingPattern>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_error_handling(content),
        Some(ext) if is_script_ext(ext) && !typescript::is_minified(path, content) => {
            typescript::extract_error_handling(path, content)
        }
        Some("py") => python::extract_error_handling(content),
        Some("go") => go::extract_error_handling(content),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_error_handling(content),
        _ => Ok(Vec::new()),
    }
}

pub fn extract_telemetry_patterns(path: &Path, content: &str) -> Result<Vec<TelemetryPattern>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_telemetry_patterns(content),
        Some(ext) if is_script_ext(ext) && !typescript::is_minified(path, content) => {
            typescript::extract_telemetry_patterns(path, content)
        }
        Some("py") => python::extract_telemetry_patterns(content),
        Some("go") => go::extract_telemetry_patterns(content),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_telemetry_patterns(content),
        _ => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0792: only a script that a tool shortened says nothing.
    #[test]
    fn routes_and_patterns_are_read_from_every_script() {
        let text = "app.get('/users', getUsers);\n\
                    try { f(); } catch (e) { logger.error('x'); }\n\
                    prom.Counter('x');\n";
        let rows = |file: &str, text: &str| {
            let path = Path::new(file);
            [
                extract_routes(path, text, &[]).unwrap().len(),
                extract_logging_patterns(path, text).unwrap().len(),
                extract_error_handling(path, text).unwrap().len(),
                extract_telemetry_patterns(path, text).unwrap().len(),
            ]
        };
        let expected = rows("src/a.ts", text);
        assert_eq!(expected[0], 1);
        assert!(expected[1..].iter().all(|n| *n > 0), "{expected:?}");
        for extension in ["tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"] {
            let file = format!("src/a.{extension}");
            assert_eq!(rows(&file, text), expected, "{file}");
        }
        assert_eq!(rows("src/a.min.js", text), [0; 4]);
        let one_line = text.replace('\n', " ").repeat(200);
        assert_eq!(rows("src/a.js", &one_line), [0; 4]);
    }

    /// 0789: evidence is cut to a length, and a cut inside a letter stopped the
    /// whole index run.
    #[test]
    fn a_long_text_with_letters_outside_ascii_is_read() {
        // File, content with `@` for the long text, and the rows it gives.
        let cases = [
            (
                "a.ts",
                "console.log('@');\nlogger.info('@');\nprom.Counter('@');\n\
                 try { f(); } catch (e) { throw new Error('@'); }\n",
                3,
            ),
            (
                "a.py",
                "import logging\ndef f():\n    logging.info('@')\n    logger.info('@')\n    print('@')\n",
                3,
            ),
            (
                "a.go",
                "package a\nimport (\"log/slog\"; \"errors\"; \"net/http\"; \"go.uber.org/zap\")\n\
                 func F() {\n slog.Info(\"@\")\n zap.L().Info(\"@\")\n errors.Is(e, G(\"@\"))\n\
                 http.HandleFunc(\"/@\", F)\n}\n",
                3,
            ),
            ("a.cpp", "void g() {}\nvoid f() { make(\"@\").run(); }\n", 1),
        ];
        for (file, content, at_least) in cases {
            for letter in ["é", "漢", "🦀"] {
                for before in 0..4 {
                    let long = format!("{}{}", "x".repeat(before), letter.repeat(100));
                    let content = content.replace('@', &long);
                    let path = Path::new(file);
                    let symbols = parse_symbols(path, &content).unwrap().unwrap();
                    let rows = extract_logging_patterns(path, &content).unwrap().len()
                        + extract_error_handling(path, &content).unwrap().len()
                        + extract_telemetry_patterns(path, &content).unwrap().len()
                        + extract_routes(path, &content, &symbols).unwrap().len()
                        + extract_calls(path, &content, &symbols).unwrap().len();
                    assert!(rows >= at_least, "{file}: {rows}");
                }
            }
        }
    }
}
