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
use crate::index::routes::ExtractedRoute;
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
        "ts" | "tsx" | "js" | "jsx" => typescript::extract_symbols(content, Some(path)),
        "py" => python::extract_symbols(content),
        "go" => go::extract_symbols(content),
        "java" => java::extract_symbols(content),
        ext if is_cpp_ext(ext) => cpp::extract_symbols(content),
        _ => Ok(None),
    }
}

/// What the grammar says about a source text.
pub(crate) struct SyntaxFacts {
    pub has_errors: bool,
    /// Byte ranges of all comments.
    pub comments: Vec<std::ops::Range<usize>>,
}

/// `None` for a language that is not supported or cannot be parsed at all.
pub(crate) fn syntax_facts(path: &Path, content: &str) -> Option<SyntaxFacts> {
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let language: tree_sitter::Language = match extension {
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "ts" | "tsx" | "js" | "jsx" => typescript::select_ts_language(Some(path)),
        "py" => tree_sitter_python::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        ext if is_cpp_ext(ext) => tree_sitter_cpp::LANGUAGE.into(),
        _ => return None,
    };
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).ok()?;
    let tree = parser.parse(content, None)?;

    let mut comments = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind().ends_with("comment") {
            comments.push(node.start_byte()..node.end_byte());
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    Some(SyntaxFacts {
        has_errors: tree.root_node().has_error(),
        comments,
    })
}

pub fn extract_calls(path: &Path, content: &str, symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_calls(path, content, symbols),
        Some("ts") | Some("tsx") => typescript::extract_calls(path, content, symbols),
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
        Some("ts") | Some("tsx") => typescript::extract_routes(content, symbols),
        Some("py") => python::extract_routes(content, symbols),
        Some("go") => go::extract_routes(content, symbols),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_routes(content, symbols),
        _ => Ok(Vec::new()),
    }
}

pub fn extract_data_models(
    path: &Path,
    content: &str,
    symbols: &[Symbol],
) -> Result<Vec<ExtractedModel>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_data_models(content, &path.to_string_lossy(), symbols),
        Some("ts") | Some("tsx") => {
            typescript::extract_data_models(content, &path.to_string_lossy(), symbols)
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
        Some("ts") | Some("tsx") => typescript::extract_logging_patterns(content),
        Some("py") => python::extract_logging_patterns(content),
        Some("go") => go::extract_logging_patterns(content),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_logging_patterns(content),
        _ => Ok(Vec::new()),
    }
}

pub fn extract_error_handling(path: &Path, content: &str) -> Result<Vec<ErrorHandlingPattern>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_error_handling(content),
        Some("ts") | Some("tsx") => typescript::extract_error_handling(content),
        Some("py") => python::extract_error_handling(content),
        Some("go") => go::extract_error_handling(content),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_error_handling(content),
        _ => Ok(Vec::new()),
    }
}

pub fn extract_telemetry_patterns(path: &Path, content: &str) -> Result<Vec<TelemetryPattern>> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust::extract_telemetry_patterns(content),
        Some("ts") | Some("tsx") => typescript::extract_telemetry_patterns(content),
        Some("py") => python::extract_telemetry_patterns(content),
        Some("go") => go::extract_telemetry_patterns(content),
        Some(ext) if is_cpp_ext(ext) => cpp::extract_telemetry_patterns(content),
        _ => Ok(Vec::new()),
    }
}
