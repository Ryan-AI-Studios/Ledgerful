use crate::impact::packet::{AnalysisStatus, FileAnalysisStatus};
use crate::index::languages::{Language, parse_symbols};
use crate::index::metrics::{ComplexityScorer, SymbolComplexity};
use crate::index::references::extract_import_export;
use crate::index::runtime_usage::extract_runtime_usage;
use crate::index::symbols::Symbol;
use crate::util::fs::read_to_string_with_encoding;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub struct AnalysisOutcome {
    pub symbols: Option<Vec<crate::index::symbols::Symbol>>,
    pub imports: Option<crate::index::references::ImportExport>,
    pub runtime_usage: Option<crate::index::runtime_usage::RuntimeUsage>,
    pub analysis_status: FileAnalysisStatus,
    pub analysis_warnings: Vec<String>,
    /// Source text from the encoding-aware read; `None` on early-return paths.
    pub content: Option<Arc<str>>,
}

/// The score of `symbol` among the functions of its name: that of the function at
/// its place, not of a helper of the same name inside it or elsewhere (0802).
/// Without one there, such as for a declaration without a body, that of the only
/// function of the name.
fn score_of<'a>(symbol: &Symbol, named: &[&'a SymbolComplexity]) -> Option<&'a SymbolComplexity> {
    let place = symbol.byte_start.zip(symbol.byte_end);
    let at_place = place.and_then(|(start, end)| {
        let (start, end) = (usize::try_from(start).ok()?, usize::try_from(end).ok()?);
        let inside = named
            .iter()
            .filter(|function| start <= function.span.0 && function.span.1 <= end);
        // The outermost one begins first.
        inside.min_by_key(|function| (function.span.0, std::cmp::Reverse(function.span.1)))
    });
    match (at_place, named) {
        (Some(function), _) => Some(function),
        (None, [only]) => Some(only),
        _ => None,
    }
}

/// Analyzes a single file to extract symbols, imports, and runtime usage patterns.
/// This is the core logic for the indexing of individual files.
pub fn analyze_file(relative_path: &Path, base_dir: &Path) -> AnalysisOutcome {
    let full_path = base_dir.join(relative_path);
    let mut warnings = Vec::new();
    let mut status = FileAnalysisStatus::default();

    let Some(extension) = relative_path.extension().and_then(|ext| ext.to_str()) else {
        status.symbols = AnalysisStatus::Unsupported;
        status.imports = AnalysisStatus::Unsupported;
        status.runtime_usage = AnalysisStatus::Unsupported;
        warnings.push(format!(
            "{relative_path:?}: analysis unsupported for files without an extension"
        ));
        return AnalysisOutcome {
            symbols: None,
            imports: None,
            runtime_usage: None,
            analysis_status: status,
            analysis_warnings: warnings,
            content: None,
        };
    };

    let supported = matches!(
        extension,
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "mts"
            | "cts"
            | "py"
            | "go"
            | "java"
            | "md"
            | "c"
            | "h"
            | "cpp"
            | "cc"
            | "cxx"
            | "hpp"
            | "hh"
            | "hxx"
            | "h++"
    );
    if !supported {
        status.symbols = AnalysisStatus::Unsupported;
        status.imports = AnalysisStatus::Unsupported;
        status.runtime_usage = AnalysisStatus::Unsupported;
        warnings.push(format!(
            "{}: analysis unsupported for extension .{}",
            relative_path.display(),
            extension
        ));
        return AnalysisOutcome {
            symbols: None,
            imports: None,
            runtime_usage: None,
            analysis_status: status,
            analysis_warnings: warnings,
            content: None,
        };
    }

    let content = match read_to_string_with_encoding(&full_path) {
        Ok(content) => content,
        Err(err) => {
            status.symbols = AnalysisStatus::ReadFailed;
            status.imports = AnalysisStatus::ReadFailed;
            status.runtime_usage = AnalysisStatus::ReadFailed;
            warnings.push(format!(
                "{}: failed to read file: {}",
                relative_path.display(),
                err
            ));
            return AnalysisOutcome {
                symbols: None,
                imports: None,
                runtime_usage: None,
                analysis_status: status,
                analysis_warnings: warnings,
                content: None,
            };
        }
    };
    let content: Arc<str> = Arc::from(content);

    let mut symbols = match parse_symbols(relative_path, content.as_ref()) {
        Ok(symbols) => {
            status.symbols = AnalysisStatus::Ok;
            symbols
        }
        Err(err) => {
            status.symbols = AnalysisStatus::ExtractionFailed;
            warnings.push(format!(
                "{}: symbol extraction failed: {}",
                relative_path.display(),
                err
            ));
            None
        }
    };

    // Integrate Complexity Scoring
    if let (Some(syms), Some(lang)) = (&mut symbols, Language::from_extension(extension)) {
        let scorer = crate::index::metrics::NativeComplexityScorer::new();
        if let Some(path) = camino::Utf8Path::from_path(relative_path) {
            match scorer.score_file(path, content.as_ref(), lang) {
                Ok(file_complexity) => {
                    let mut by_name: HashMap<&str, Vec<&SymbolComplexity>> = HashMap::new();
                    for function in &file_complexity.functions {
                        by_name.entry(&function.name).or_default().push(function);
                    }
                    for sym in syms {
                        let named = by_name.get(sym.name.as_str());
                        if let Some(symbol_complexity) = named.and_then(|n| score_of(sym, n)) {
                            sym.cognitive_complexity = Some(symbol_complexity.cognitive as i32);
                            sym.cyclomatic_complexity = Some(symbol_complexity.cyclomatic as i32);
                        }
                    }
                }
                Err(e) => {
                    warnings.push(format!(
                        "{}: complexity scoring failed: {e}",
                        relative_path.display()
                    ));
                }
            }
        } else {
            warnings.push(format!(
                "{}: complexity scoring skipped: path is not valid UTF-8",
                relative_path.display()
            ));
        }
    }

    let imports = match extract_import_export(relative_path, content.as_ref()) {
        Ok(imports) => {
            status.imports = AnalysisStatus::Ok;
            imports
        }
        Err(err) => {
            status.imports = AnalysisStatus::ExtractionFailed;
            warnings.push(format!(
                "{}: import/export extraction failed: {}",
                relative_path.display(),
                err
            ));
            None
        }
    };

    status.runtime_usage = AnalysisStatus::Ok;
    let runtime_usage = extract_runtime_usage(relative_path, content.as_ref());

    AnalysisOutcome {
        symbols,
        imports,
        runtime_usage,
        analysis_status: status,
        analysis_warnings: warnings,
        content: Some(content),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_analyze_file_marks_unsupported_extensions() {
        let tmp = tempdir().unwrap();
        let path = Path::new("notes.txt");

        let outcome = analyze_file(path, tmp.path());

        assert_eq!(outcome.analysis_status.symbols, AnalysisStatus::Unsupported);
        assert_eq!(outcome.analysis_status.imports, AnalysisStatus::Unsupported);
        assert_eq!(
            outcome.analysis_status.runtime_usage,
            AnalysisStatus::Unsupported
        );
        assert_eq!(outcome.analysis_warnings.len(), 1);
        assert!(outcome.analysis_warnings[0].contains("unsupported"));
    }

    /// 0802: functions of one name in a file keep their own scores.
    #[test]
    fn a_symbol_has_the_score_of_the_function_at_its_place() {
        let heavy = "if (a) { return 1; } if (b) { return 2; } return 3;";
        let script = format!(
            "function check(a, b) {{ {heavy} }}\n\
             export function Field() {{ const check = () => 1; return check(); }}\n\
             class Repo {{ save(a, b) {{ {heavy} }} }}\n\
             export function useSave() {{ const save = async () => 1; return save; }}\n\
             function send(a, b) {{ const send = function () {{}}; {heavy} }}\n\
             function setup() {{ exports.go = function (a, b) {{ {heavy} }}; }}\n\
             function go() {{ return 1; }}\n"
        );
        let rust = "struct A;\nstruct B;\n\
                    impl A { fn new(n: u8) -> u8 { if n > 1 { 1 } else { 2 } } }\n\
                    impl B { fn new() -> u8 { 1 } }\n";
        let python = "def load(a):\n    if a:\n        return 1\n    return 2\n\n\
                      def other():\n    def load():\n        return 1\n    return load\n";
        let tmp = tempdir().unwrap();
        let mut found = Vec::new();
        for (path, source) in [("a.ts", script.as_str()), ("b.rs", rust), ("c.py", python)] {
            std::fs::write(tmp.path().join(path), source).unwrap();
            let symbols = analyze_file(Path::new(path), tmp.path()).symbols.unwrap();
            for symbol in symbols {
                if let (Some(line), Some(score)) = (symbol.line_start, symbol.cyclomatic_complexity)
                {
                    found.push(format!("{path}:{line} {} {score}", symbol.name));
                }
            }
        }
        found.sort();
        assert_eq!(
            found,
            [
                "a.ts:1 check 3",
                "a.ts:2 Field 1",
                "a.ts:2 check 1",
                "a.ts:3 save 3",
                "a.ts:4 save 1",
                "a.ts:4 useSave 1",
                "a.ts:5 send 1",
                "a.ts:5 send 3",
                "a.ts:6 setup 3",
                "a.ts:7 go 1",
                "b.rs:3 new 2",
                "b.rs:4 new 1",
                "c.py:1 load 2",
                "c.py:6 other 1",
                "c.py:7 load 1",
            ]
        );
    }

    #[test]
    fn test_analyze_file_real_run_ignores_heavier_anonymous_run() {
        let tmp = tempdir().unwrap();
        let relative = Path::new("Host.java");
        let source = r#"
package com.example;
public class Host {
  void run() {
    if (true) {}
  }
  void start() {
    Runnable r = new Runnable() {
      public void run() {
        if (true) {
          if (false) {}
        }
      }
    };
  }
}
"#;
        std::fs::write(tmp.path().join(relative), source).unwrap();
        let outcome = analyze_file(relative, tmp.path());
        let symbols = outcome.symbols.expect("java symbols");
        let run = symbols
            .iter()
            .find(|sym| sym.name == "run")
            .expect("run symbol");
        assert_eq!(
            run.cyclomatic_complexity,
            Some(2),
            "real run is base + one if; anonymous run must not paint it"
        );
    }

    #[test]
    fn test_analyze_file_marks_read_failures() {
        let tmp = tempdir().unwrap();
        let path = Path::new("missing.rs");

        let outcome = analyze_file(path, tmp.path());

        assert_eq!(outcome.analysis_status.symbols, AnalysisStatus::ReadFailed);
        assert_eq!(outcome.analysis_status.imports, AnalysisStatus::ReadFailed);
        assert_eq!(
            outcome.analysis_status.runtime_usage,
            AnalysisStatus::ReadFailed
        );
        assert_eq!(outcome.analysis_warnings.len(), 1);
        assert!(outcome.analysis_warnings[0].contains("failed to read file"));
    }

    /// DoD-1 / 0165: production `analyze_file` path accepts `.cpp` (D2 gate) and
    /// extracts non-empty non-anonymous symbol names — not only direct extractors.
    #[test]
    fn test_analyze_file_cpp_symbols_via_production_path() {
        let tmp = tempdir().unwrap();
        let rel = Path::new("widget.cpp");
        let full = tmp.path().join(rel);
        std::fs::write(
            &full,
            r#"
int helper(int x) { return x + 1; }
int caller() { return helper(0); }
"#,
        )
        .unwrap();

        let outcome = analyze_file(rel, tmp.path());

        assert_eq!(
            outcome.analysis_status.symbols,
            AnalysisStatus::Ok,
            "cpp must not be unsupported/failed; warnings={:?}",
            outcome.analysis_warnings
        );
        let symbols = outcome.symbols.expect("symbols present when status is Ok");
        let named: Vec<_> = symbols
            .iter()
            .filter(|s| !s.name.is_empty() && s.name != "<anonymous>")
            .collect();
        assert!(
            !named.is_empty(),
            "expected non-empty non-anonymous C++ symbols; symbols={symbols:?}"
        );
        let names: Vec<&str> = named.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"helper") && names.contains(&"caller"),
            "expected helper/caller; names={names:?}"
        );
    }

    #[test]
    fn test_analyze_file_java_symbols_via_production_path() {
        use crate::index::orchestrator::SUPPORTED_EXTENSIONS;
        use crate::index::symbols::SymbolKind;

        assert!(
            SUPPORTED_EXTENSIONS.contains(&"java"),
            "walker must admit .java; got {SUPPORTED_EXTENSIONS:?}"
        );

        let tmp = tempdir().unwrap();
        let rel = Path::new("User.java");
        let full = tmp.path().join(rel);
        std::fs::write(
            &full,
            r#"
package com.example;
public class User {
  public User() {
    if (true) {}
  }
  public void create(boolean a, boolean b) {
    if (a && b) {
      save();
    }
  }
  private void save() {}
}
"#,
        )
        .unwrap();

        let outcome = analyze_file(rel, tmp.path());
        assert_eq!(
            outcome.analysis_status.symbols,
            AnalysisStatus::Ok,
            "java must not be unsupported/failed; warnings={:?}",
            outcome.analysis_warnings
        );
        let symbols = outcome.symbols.expect("symbols present when status is Ok");
        let class = symbols
            .iter()
            .find(|s| s.name == "User" && s.kind == SymbolKind::Class)
            .expect("User class");
        assert!(
            class.cyclomatic_complexity.is_none(),
            "constructor complexity must not sit on the Class row; class={class:?}"
        );
        let init = symbols
            .iter()
            .find(|s| s.name == "<init>" && s.kind == SymbolKind::Method)
            .expect("<init>");
        assert!(
            init.cyclomatic_complexity.unwrap_or(0) >= 2,
            "constructor if scores on <init>; init={init:?}"
        );
        let create = symbols
            .iter()
            .find(|s| s.name == "create" && s.kind == SymbolKind::Method)
            .expect("create");
        assert_eq!(create.cyclomatic_complexity, Some(3));
        assert_eq!(create.cognitive_complexity, Some(2));
        assert_eq!(
            create.qualified_name.as_deref(),
            Some("com.example.User.create")
        );
    }

    #[test]
    fn companion_class_constructors_share_first_init_complexity() {
        use crate::index::symbols::SymbolKind;

        let tmp = tempdir().unwrap();
        let rel = Path::new("Widget.java");
        let full = tmp.path().join(rel);
        std::fs::write(
            &full,
            r#"
package com.example;
public class Widget {
  Widget() {
    if (true) {}
  }
}
class Dual {
  Dual() {
    if (true) {
      if (true) {}
    }
  }
}
"#,
        )
        .unwrap();

        let outcome = analyze_file(rel, tmp.path());
        let symbols = outcome.symbols.expect("symbols present when status is Ok");
        let widget_init = symbols
            .iter()
            .find(|s| {
                s.name == "<init>"
                    && s.kind == SymbolKind::Method
                    && s.qualified_name.as_deref() == Some("com.example.Widget.<init>")
            })
            .expect("Widget.<init>");
        let dual_init = symbols
            .iter()
            .find(|s| {
                s.name == "<init>"
                    && s.kind == SymbolKind::Method
                    && s.qualified_name.as_deref() == Some("com.example.Dual.<init>")
            })
            .expect("Dual.<init>");
        let first = widget_init.cyclomatic_complexity;
        assert!(
            first.unwrap_or(0) >= 2,
            "Widget constructor if must score; widget={widget_init:?}"
        );
        assert_eq!(
            dual_init.cyclomatic_complexity, first,
            "companion Dual.<init> shares the first <init> score; widget={widget_init:?} dual={dual_init:?}"
        );
    }
}
