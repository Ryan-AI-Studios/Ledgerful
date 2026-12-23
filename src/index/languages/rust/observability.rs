//! Logging, error handling and telemetry of one Rust file (0737).
//!
//! The parser gives a `macro_invocation` node for a macro that stands in code,
//! and only tokens for one that stands in the arguments of another macro. Both
//! are read; comments and strings are neither.

use crate::index::languages::rust::common::{find_child_by_kind, node_text};
use crate::index::languages::rust::symbols::cfg_attr_is_exact_test;
use crate::index::observability::{
    ErrorHandlingPattern, LogLevel, LoggingPattern, TelemetryPattern,
};
use miette::{IntoDiagnostic, Result};
use tree_sitter::{Node, Parser};

/// The three lists of one file, in the order of the walk.
#[derive(Debug, Default)]
pub struct RustObservability {
    pub logging: Vec<LoggingPattern>,
    pub errors: Vec<ErrorHandlingPattern>,
    pub telemetry: Vec<TelemetryPattern>,
}

pub fn extract_observability(content: &str) -> Result<RustObservability> {
    let mut parser = Parser::new();
    let language = tree_sitter_rust::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = parser
        .parse(content, None)
        .ok_or_else(|| miette::miette!("Failed to parse Rust content"))?;

    let mut walker = Walker {
        content,
        found: RustObservability::default(),
        bare_logs: Vec::new(),
        imports_log: false,
        imports_tracing: false,
    };
    walker.walk(tree.root_node(), false);
    Ok(walker.finish())
}

struct Walker<'s> {
    content: &'s str,
    found: RustObservability,
    /// Logging rows of a bare name: their framework depends on the imports.
    bare_logs: Vec<usize>,
    imports_log: bool,
    imports_tracing: bool,
}

impl Walker<'_> {
    fn finish(mut self) -> RustObservability {
        if self.imports_log && !self.imports_tracing {
            for index in &self.bare_logs {
                if let Some(row) = self.found.logging.get_mut(*index) {
                    row.framework = "log".to_string();
                }
            }
        }
        self.found
    }

    fn walk(&mut self, node: Node<'_>, in_test: bool) {
        match node.kind() {
            "use_declaration" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    self.use_roots(argument);
                }
                return;
            }
            "macro_invocation" => self.macro_invocation(node, in_test),
            // `token_repetition` is `$( .. )*` in a macro definition.
            "token_tree" | "token_repetition" => self.token_tree(node, in_test),
            _ => {}
        }
        self.walk_children(node, in_test);
    }

    /// Attributes are siblings before their item, so they are handled here.
    fn walk_children(&mut self, node: Node<'_>, in_test: bool) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let in_test = in_test
            || (matches!(node.kind(), "source_file" | "declaration_list")
                && children.iter().any(|child| {
                    child.kind() == "inner_attribute_item" && self.is_cfg_test(*child)
                }));

        let mut attributes: Vec<Node<'_>> = Vec::new();
        for child in children {
            match child.kind() {
                "attribute_item" => attributes.push(child),
                "inner_attribute_item" | "line_comment" | "block_comment" => {}
                kind => {
                    let item_in_test = in_test
                        || attributes.iter().any(|attribute| match kind {
                            "function_item" => self.is_test_function(*attribute),
                            "mod_item" => self.is_cfg_test(*attribute),
                            _ => false,
                        });
                    self.instrument_attributes(&attributes, item_in_test);
                    attributes.clear();
                    self.walk(child, item_in_test);
                }
            }
        }
        self.instrument_attributes(&attributes, in_test);
    }

    /// The path of `#[path(..)]`, without spaces.
    fn attribute_path(&self, item: Node<'_>) -> String {
        find_child_by_kind(item, "attribute")
            .and_then(|attribute| attribute.named_child(0))
            .map(|path| {
                node_text(path, self.content)
                    .split_whitespace()
                    .collect::<String>()
            })
            .unwrap_or_default()
    }

    fn is_test_function(&self, item: Node<'_>) -> bool {
        self.attribute_path(item).rsplit("::").next() == Some("test")
    }

    fn is_cfg_test(&self, item: Node<'_>) -> bool {
        find_child_by_kind(item, "attribute")
            .is_some_and(|attribute| cfg_attr_is_exact_test(node_text(attribute, self.content)))
    }

    fn instrument_attributes(&mut self, attributes: &[Node<'_>], in_test: bool) {
        for item in attributes {
            if !matches!(
                self.attribute_path(*item).as_str(),
                "instrument" | "tracing::instrument"
            ) {
                continue;
            }
            self.found.telemetry.push(TelemetryPattern {
                line_start: item.start_position().row as i32 + 1,
                level: None,
                framework: "tracing".to_string(),
                in_test,
                confidence: 1.0,
                evidence: node_text(*item, self.content).chars().take(100).collect(),
            });
        }
    }

    fn macro_invocation(&mut self, node: Node<'_>, in_test: bool) {
        let content = self.content;
        let Some(called) = node.child_by_field_name("macro") else {
            return;
        };
        let (path, name) = if called.kind() == "scoped_identifier" {
            let (Some(path), Some(name)) = (
                called.child_by_field_name("path"),
                called.child_by_field_name("name"),
            ) else {
                return;
            };
            (Some(node_text(path, content)), node_text(name, content))
        } else {
            (None, node_text(called, content))
        };
        self.macro_use(path, name, node, node.end_byte(), in_test);
    }

    /// The uses inside macro arguments: name, `!`, token tree. Nested token
    /// trees are reached by `walk`.
    fn token_tree(&mut self, node: Node<'_>, in_test: bool) {
        let content = self.content;
        let mut cursor = node.walk();
        let tokens: Vec<Node<'_>> = node
            .children(&mut cursor)
            .filter(|token| !matches!(token.kind(), "line_comment" | "block_comment"))
            .collect();
        for (index, window) in tokens.windows(3).enumerate() {
            let [name, bang, arguments] = window else {
                continue;
            };
            if name.kind() != "identifier" || bang.kind() != "!" || arguments.kind() != "token_tree"
            {
                continue;
            }
            let (path, start) = match &tokens[..index] {
                [head @ .., path, separator] if separator.kind() == "::" => {
                    // `a::tracing::info!` and `<T>::info!` are other paths.
                    if path.kind() != "identifier"
                        || head.last().is_some_and(|token| token.kind() == "::")
                    {
                        continue;
                    }
                    (Some(node_text(*path, content)), *path)
                }
                [separator] if separator.kind() == "::" => continue,
                _ => (None, *name),
            };
            self.macro_use(
                path,
                node_text(*name, content),
                start,
                arguments.end_byte(),
                in_test,
            );
        }
    }

    /// One use of the macro `name` with `path`, from the start of `start` to
    /// `end_byte`.
    fn macro_use(
        &mut self,
        path: Option<&str>,
        name: &str,
        start: Node<'_>,
        end_byte: usize,
        in_test: bool,
    ) {
        if !matches!(path, None | Some("tracing" | "log")) {
            return;
        }
        let line_start = start.start_position().row as i32 + 1;
        let evidence: String = self
            .content
            .get(start.start_byte()..end_byte)
            .unwrap_or_default()
            .chars()
            .take(100)
            .collect();

        if let Some(level) = log_level(name) {
            if path.is_none() {
                self.bare_logs.push(self.found.logging.len());
            }
            if level == LogLevel::Error {
                self.found.errors.push(ErrorHandlingPattern {
                    line_start,
                    level: Some(level),
                    framework: "error!".to_string(),
                    in_test,
                    confidence: 1.0,
                    evidence: evidence.clone(),
                });
            }
            self.found.logging.push(LoggingPattern {
                line_start,
                level: Some(level),
                framework: path.unwrap_or("tracing").to_string(),
                in_test,
                confidence: 1.0,
                evidence,
            });
        } else if path != Some("log")
            && let Some(level) = span_level(name)
        {
            self.found.telemetry.push(TelemetryPattern {
                line_start,
                level,
                framework: "tracing".to_string(),
                in_test,
                confidence: 1.0,
                evidence,
            });
        }
    }

    /// Notes whether a `use` starts at the crate `log` or `tracing`.
    fn use_roots(&mut self, node: Node<'_>) {
        match node.kind() {
            "identifier" => match node_text(node, self.content) {
                "log" => self.imports_log = true,
                "tracing" => self.imports_tracing = true,
                _ => {}
            },
            "scoped_identifier" => {
                let root = node
                    .child_by_field_name("path")
                    .or_else(|| node.child_by_field_name("name"));
                if let Some(root) = root {
                    self.use_roots(root);
                }
            }
            "use_as_clause" => {
                if let Some(path) = node.child_by_field_name("path") {
                    self.use_roots(path);
                }
            }
            "scoped_use_list" => {
                let root = node
                    .child_by_field_name("path")
                    .or_else(|| node.child_by_field_name("list"));
                if let Some(root) = root {
                    self.use_roots(root);
                }
            }
            "use_list" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.use_roots(child);
                }
            }
            "use_wildcard" => {
                if let Some(path) = node.named_child(0) {
                    self.use_roots(path);
                }
            }
            _ => {}
        }
    }
}

fn log_level(name: &str) -> Option<LogLevel> {
    match name {
        "trace" => Some(LogLevel::Trace),
        "debug" => Some(LogLevel::Debug),
        "info" => Some(LogLevel::Info),
        "warn" => Some(LogLevel::Warn),
        "error" => Some(LogLevel::Error),
        _ => None,
    }
}

/// `None`: not a span macro. `Some(None)`: a span without a level in its name.
fn span_level(name: &str) -> Option<Option<LogLevel>> {
    if name == "span" {
        return Some(None);
    }
    name.strip_suffix("_span").and_then(log_level).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(source: &str) -> RustObservability {
        extract_observability(source).expect("parse")
    }

    fn levels(source: &str) -> Vec<(i32, Option<LogLevel>)> {
        extract(source)
            .logging
            .iter()
            .map(|row| (row.line_start, row.level))
            .collect()
    }

    fn frameworks(source: &str) -> Vec<String> {
        extract(source)
            .logging
            .into_iter()
            .map(|row| row.framework)
            .collect()
    }

    #[test]
    fn each_log_macro_is_one_row_with_its_level_and_line() {
        let source = "fn f() {\n    trace!(\"a\");\n    debug!(\"b\");\n    \
                      tracing::info!(\"c\");\n    log::warn!(\"d\");\n    error!{\"e\"}\n}\n";
        assert_eq!(
            levels(source),
            vec![
                (2, Some(LogLevel::Trace)),
                (3, Some(LogLevel::Debug)),
                (4, Some(LogLevel::Info)),
                (5, Some(LogLevel::Warn)),
                (6, Some(LogLevel::Error)),
            ]
        );
    }

    #[test]
    fn a_call_that_encloses_a_macro_adds_no_row() {
        let source = "fn f() {\n    a(b(c(|| tracing::warn!(\"x\"))));\n}\n";
        assert_eq!(levels(source), vec![(2, Some(LogLevel::Warn))]);
    }

    #[test]
    fn other_paths_and_names_do_not_count() {
        let source = "fn f() {\n    my_info!(\"a\");\n    foo::info!(\"b\");\n    \
                      my::tracing::info!(\"c\");\n    m! { my_info!(\"d\"); foo::info!(\"e\"); \
                      my::tracing::info!(\"f\"); crate::info!(\"g\"); ::info!(\"h\") }\n}\n";
        assert!(extract(source).logging.is_empty());
    }

    #[test]
    fn a_use_inside_macro_arguments_counts_once() {
        let source = "fn f() {\n    tokio::select! {\n        _ = a() => {\n            \
                      other!(tracing::info!(\"x {}\", error!(\"y\")));\n        }\n    }\n}\n";
        assert_eq!(
            levels(source),
            vec![(4, Some(LogLevel::Info)), (4, Some(LogLevel::Error))]
        );
        let found = extract(source);
        assert_eq!(found.errors.len(), 1);
        assert_eq!(
            found.logging[0].evidence,
            "tracing::info!(\"x {}\", error!(\"y\"))"
        );
    }

    #[test]
    fn a_use_in_a_repetition_of_a_macro_definition_counts() {
        let source = "macro_rules! m {\n    ($($x:expr),*) => {\n        \
                      $( info!(\"{}\", $x); )*\n    };\n}\n";
        assert_eq!(levels(source), vec![(3, Some(LogLevel::Info))]);
    }

    #[test]
    fn text_in_comments_and_strings_does_not_count() {
        let source = "// info!(\"a\")\n/* error!(\"b\") */\n/// warn!(\"c\")\nfn f() {\n    \
                      let _ = \"debug!(x) info_span!(y)\";\n    \
                      println!(\"trace!(z) #[instrument]\");\n}\n";
        let found = extract(source);
        assert!(found.logging.is_empty());
        assert!(found.errors.is_empty());
        assert!(found.telemetry.is_empty());
    }

    #[test]
    fn the_framework_follows_the_path_then_the_imports() {
        let bare = "fn f() { info!(\"a\"); }\n";
        assert_eq!(frameworks(bare), vec!["tracing"]);
        for import in [
            "use log::info;",
            "use log::{info, warn};",
            "use log::info as note;",
            "use log::*;",
        ] {
            assert_eq!(frameworks(&format!("{import}\n{bare}")), vec!["log"]);
        }
        let both = format!("use log::warn;\nuse tracing::info;\n{bare}");
        assert_eq!(frameworks(&both), vec!["tracing"]);
        let local = format!("use crate::log::info;\n{bare}");
        assert_eq!(frameworks(&local), vec!["tracing"]);
        let paths = "use log::info;\nfn f() { tracing::info!(\"a\"); log::info!(\"b\"); }\n";
        assert_eq!(frameworks(paths), vec!["tracing", "log"]);
    }

    #[test]
    fn error_rows_are_the_error_macros_only() {
        let source = "fn f() {\n    assert_eq!(a, \"error!\");\n    wrap!(b);\n    \
                      tracing::error!(\"c\");\n    my_error!(\"d\");\n}\n";
        let found = extract(source);
        assert_eq!(found.errors.len(), 1);
        assert_eq!(found.errors[0].line_start, 4);
        assert_eq!(found.errors[0].framework, "error!");
    }

    #[test]
    fn telemetry_is_spans_and_not_log_lines() {
        let source = "fn f() {\n    info!(\"a\");\n    span!(Level::INFO, \"s\");\n    \
                      trace_span!(\"s\");\n    tracing::debug_span!(\"s\");\n    \
                      let _e = info_span!(\"s\").entered();\n    warn_span!(\"s\");\n    \
                      m!(tracing::error_span!(\"s\"));\n    log::info_span!(\"s\");\n}\n";
        let found: Vec<_> = extract(source)
            .telemetry
            .iter()
            .map(|row| (row.line_start, row.level))
            .collect();
        assert_eq!(
            found,
            vec![
                (3, None),
                (4, Some(LogLevel::Trace)),
                (5, Some(LogLevel::Debug)),
                (6, Some(LogLevel::Info)),
                (7, Some(LogLevel::Warn)),
                (8, Some(LogLevel::Error)),
            ]
        );
    }

    #[test]
    fn instrument_attributes_are_telemetry() {
        let source = "#[instrument]\nfn a() {}\n\n#[tracing::instrument(skip(x), level = \"debug\")]\n\
                      fn b(x: u8) {}\n\nstruct S;\nimpl S {\n    #[instrument(name = \"c\")]\n    \
                      fn c() {}\n}\n#[other::instrument]\nfn d() {}\n";
        let found: Vec<_> = extract(source)
            .telemetry
            .iter()
            .map(|row| (row.line_start, row.level, row.in_test))
            .collect();
        assert_eq!(
            found,
            vec![(1, None, false), (4, None, false), (9, None, false)]
        );
    }

    #[test]
    fn test_functions_are_marked() {
        let source = "#[test]\nfn a() { info!(\"a\"); }\n\n#[tokio::test(flavor = \"multi_thread\")]\n\
                      // why\n#[instrument]\nasync fn b() { m!(info!(\"b\")); }\n\n\
                      fn c() { info!(\"c\"); }\n\n#[rstest]\nfn d() { info!(\"d\"); }\n";
        let found = extract(source);
        let marks: Vec<bool> = found.logging.iter().map(|row| row.in_test).collect();
        assert_eq!(marks, vec![true, true, false, false]);
        assert!(found.telemetry[0].in_test);
    }

    #[test]
    fn modules_with_cfg_test_are_marked() {
        let source = "#[cfg(test)]\nmod tests {\n    fn helper() { error!(\"a\"); }\n    \
                      mod inner { fn f() { info_span!(\"b\"); } }\n}\n\n\
                      mod second {\n    #![cfg(test)]\n    fn f() { info!(\"c\"); }\n}\n\n\
                      #[cfg(feature = \"test\")]\nmod third { fn f() { info!(\"d\"); } }\n";
        let found = extract(source);
        let marks: Vec<bool> = found.logging.iter().map(|row| row.in_test).collect();
        assert_eq!(marks, vec![true, true, false]);
        assert!(found.errors[0].in_test);
        assert!(found.telemetry[0].in_test);
    }

    #[test]
    fn evidence_is_the_first_hundred_characters() {
        let source = format!("fn f() {{ info!(\"{}\"); }}\n", "\u{e9}".repeat(200));
        let found = extract(&source);
        assert_eq!(found.logging[0].evidence.chars().count(), 100);
    }
}
