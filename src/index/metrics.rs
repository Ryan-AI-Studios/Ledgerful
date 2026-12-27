use crate::index::languages::Language;
use camino::Utf8Path;
use miette::Result;
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct FileComplexity {
    pub total_sloc: usize,
    pub functions: Vec<SymbolComplexity>,
    pub ast_incomplete: bool,
    pub complexity_capped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct SymbolComplexity {
    pub name: String,
    pub cognitive: usize,
    pub cyclomatic: usize,
    /// The bytes of the function in its file.
    #[serde(skip)]
    pub span: (usize, usize),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ComplexityResult {
    Scored(FileComplexity),
    NotApplicable { reason: String },
}

pub trait ComplexityScorer {
    fn score_file(
        &self,
        path: &Utf8Path,
        source: &str,
        language: Language,
    ) -> Result<FileComplexity>;
}

pub struct NativeComplexityScorer;

impl Default for NativeComplexityScorer {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeComplexityScorer {
    pub fn new() -> Self {
        Self
    }

    pub fn score_supported_path(&self, path: &Utf8Path, source: &str) -> Result<ComplexityResult> {
        let Some(extension) = path.extension() else {
            return Ok(ComplexityResult::NotApplicable {
                reason: "file has no extension".to_string(),
            });
        };

        let Some(language) = Language::from_extension(extension) else {
            return Ok(ComplexityResult::NotApplicable {
                reason: format!("unsupported extension .{extension}"),
            });
        };

        if matches!(language, Language::Markdown) {
            return Ok(ComplexityResult::NotApplicable {
                reason: "complexity analysis not applicable to markdown".to_string(),
            });
        }

        self.score_file(path, source, language)
            .map(ComplexityResult::Scored)
    }

    fn calculate_cyclomatic(&self, node: Node, language: Language) -> usize {
        let mut complexity = 1; // Base complexity
        let mut cursor = node.walk();
        let mut stack = vec![node];

        while let Some(current) = stack.pop() {
            let kind = current.kind();

            let is_branch = match language {
                Language::Rust => matches!(
                    kind,
                    "if_expression"
                        | "for_expression"
                        | "while_expression"
                        | "loop_expression"
                        | "match_arm"
                        | "&&"
                        | "||"
                ),
                Language::TypeScript => matches!(
                    kind,
                    "if_statement"
                        | "for_statement"
                        | "for_in_statement"
                        | "for_of_statement"
                        | "while_statement"
                        | "do_statement"
                        | "switch_case"
                        | "switch_default"
                        | "&&"
                        | "||"
                        | "??"
                        | "ternary_expression"
                ),
                Language::Python => matches!(
                    kind,
                    "if_statement"
                        | "elif_clause"
                        | "for_statement"
                        | "while_statement"
                        | "case_clause"
                        | "except_clause"
                        | "except_group_clause"
                        | "conditional_expression"
                        | "and"
                        | "or"
                ),
                // gocognit-aligned: switch/select count as branches; cases also branch.
                Language::Go => matches!(
                    kind,
                    "if_statement"
                        | "for_statement"
                        | "expression_switch_statement"
                        | "type_switch_statement"
                        | "select_statement"
                        | "expression_case"
                        | "type_case"
                        | "communication_case"
                        | "&&"
                        | "||"
                ),
                Language::Cpp => matches!(
                    kind,
                    "if_statement"
                        | "for_statement"
                        | "for_range_loop"
                        | "while_statement"
                        | "do_statement"
                        | "switch_statement"
                        | "case_statement"
                        | "conditional_expression"
                        | "&&"
                        | "||"
                        | "catch_clause"
                ),
                Language::Java => matches!(
                    kind,
                    "if_statement"
                        | "for_statement"
                        | "enhanced_for_statement"
                        | "while_statement"
                        | "do_statement"
                        | "switch_expression"
                        | "switch_label"
                        | "catch_clause"
                        | "ternary_expression"
                        | "&&"
                        | "||"
                ),
                Language::Markdown => false,
            };

            if is_branch {
                complexity += 1;
            }

            for child in current.children(&mut cursor) {
                if skip_nested_complexity_child(current, child, language) {
                    continue;
                }
                stack.push(child);
            }
        }

        complexity
    }

    fn calculate_cognitive(&self, node: Node, language: Language) -> usize {
        self.calculate_cognitive_recursive(node, 0, language).0
    }

    fn calculate_cognitive_recursive(
        &self,
        node: Node,
        nesting: usize,
        language: Language,
    ) -> (usize, usize) {
        let mut score = 0;
        let kind = node.kind();
        let mut current_nesting = nesting;

        let is_nesting_increment = match language {
            Language::Rust => matches!(
                kind,
                "if_expression"
                    | "for_expression"
                    | "while_expression"
                    | "loop_expression"
                    | "match_expression"
            ),
            Language::TypeScript => matches!(
                kind,
                "if_statement"
                    | "for_statement"
                    | "for_in_statement"
                    | "for_of_statement"
                    | "while_statement"
                    | "do_statement"
                    | "switch_statement"
                    | "catch_clause"
            ),
            Language::Python => matches!(
                kind,
                "if_statement" | "for_statement" | "while_statement" | "try_statement"
            ),
            // gocognit: switch/select nest once (not per-case); cases are flat +1.
            Language::Go => matches!(
                kind,
                "if_statement"
                    | "for_statement"
                    | "expression_switch_statement"
                    | "type_switch_statement"
                    | "select_statement"
            ),
            Language::Cpp => matches!(
                kind,
                "if_statement"
                    | "for_statement"
                    | "for_range_loop"
                    | "while_statement"
                    | "do_statement"
                    | "switch_statement"
                    | "try_statement"
                    | "lambda_expression"
            ),
            Language::Java => matches!(
                kind,
                "if_statement"
                    | "for_statement"
                    | "enhanced_for_statement"
                    | "while_statement"
                    | "do_statement"
                    | "switch_expression"
                    | "catch_clause"
                    | "lambda_expression"
            ),
            Language::Markdown => false,
        };

        if is_nesting_increment {
            score += 1 + nesting;
            current_nesting += 1;
        } else {
            let is_other_increment = match language {
                Language::Rust => matches!(kind, "match_arm" | "&&" | "||"),
                Language::TypeScript => matches!(
                    kind,
                    "switch_case" | "&&" | "||" | "??" | "ternary_expression"
                ),
                Language::Python => matches!(
                    kind,
                    "elif_clause"
                        | "except_clause"
                        | "except_group_clause"
                        | "and"
                        | "or"
                        | "conditional_expression"
                ),
                Language::Go => matches!(
                    kind,
                    "expression_case"
                        | "type_case"
                        | "default_case"
                        | "communication_case"
                        | "goto_statement"
                        | "&&"
                        | "||"
                ),
                Language::Cpp => matches!(kind, "case_statement" | "&&" | "||" | "catch_clause"),
                Language::Java => {
                    matches!(kind, "switch_label" | "ternary_expression" | "&&" | "||")
                }
                Language::Markdown => false,
            };
            if is_other_increment {
                score += 1;
            }
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if skip_nested_complexity_child(node, child, language) {
                continue;
            }
            let (child_score, _) =
                self.calculate_cognitive_recursive(child, current_nesting, language);
            score += child_score;
        }

        (score, current_nesting)
    }
}

fn skip_nested_complexity_child(parent: Node, child: Node, language: Language) -> bool {
    match language {
        Language::Cpp => child.kind() == "function_definition",
        Language::Java => {
            matches!(
                child.kind(),
                "class_declaration"
                    | "record_declaration"
                    | "interface_declaration"
                    | "enum_declaration"
                    | "annotation_type_declaration"
                    | "method_declaration"
                    | "constructor_declaration"
                    | "compact_constructor_declaration"
            ) || crate::index::languages::java::common::skip_anonymous_or_enum_constant_body(
                parent, child,
            )
        }
        _ => false,
    }
}

impl ComplexityScorer for NativeComplexityScorer {
    fn score_file(
        &self,
        path: &Utf8Path,
        source: &str,
        language: Language,
    ) -> Result<FileComplexity> {
        let total_sloc = source.lines().count();

        // Fast-path for non-code languages
        if matches!(language, Language::Markdown) {
            return Ok(FileComplexity {
                total_sloc,
                functions: Vec::new(),
                ast_incomplete: false,
                complexity_capped: false,
            });
        }

        let complexity_capped = total_sloc > 10_000;

        if complexity_capped {
            return Ok(FileComplexity {
                total_sloc,
                functions: Vec::new(),
                ast_incomplete: false,
                complexity_capped: true,
            });
        }

        let mut parser = tree_sitter::Parser::new();
        let ts_language = match language {
            Language::Rust => tree_sitter_rust::LANGUAGE.into(),
            Language::TypeScript => {
                crate::index::languages::typescript::select_ts_language(Some(path.as_std_path()))
            }
            Language::Python => tree_sitter_python::LANGUAGE.into(),
            Language::Go => tree_sitter_go::LANGUAGE.into(),
            Language::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Language::Java => tree_sitter_java::LANGUAGE.into(),
            Language::Markdown => unreachable!(), // Handled above
        };
        parser
            .set_language(&ts_language)
            .map_err(|e| miette::miette!("TS language error: {e}"))?;

        let tree = crate::index::syntax_tree::parse(&mut parser, source)?;
        let root = tree.root_node();
        let ast_incomplete = root.has_error();

        let mut functions = Vec::new();
        let mut cursor = root.walk();
        let mut stack = vec![root];
        // By node id, the name that its host gives an arrow function or a function
        // expression (0802).
        // A host is read before what it holds.
        let mut hosted = std::collections::HashMap::new();

        while let Some(node) = stack.pop() {
            let kind = node.kind();
            if matches!(language, Language::TypeScript)
                && let Some((function, name)) =
                    crate::index::languages::typescript::hosted_function(node, source)
            {
                hosted.insert(function.id(), name);
            }
            // Without a host it has no symbol, so nothing asks for its score.
            let unasked = matches!(kind, "function_expression" | "generator_function")
                && !hosted.contains_key(&node.id());
            if !unasked
                && matches!(
                    kind,
                    "function_item"
                    | "function_definition"
                    | "method_declaration"
                    | "method_definition"
                    | "arrow_function"
                    | "function_declaration"
                    | "generator_function_declaration"
                    // A TypeScript or JavaScript expression; C++ and others have none.
                    | "function_expression"
                    | "generator_function"
                    // Go anonymous funcs/closures (goroutine bodies, callbacks).
                    | "func_literal"
                    // C++ lambdas (parity with Go func_literal).
                    | "lambda_expression"
                    | "constructor_declaration"
                    | "compact_constructor_declaration"
                )
            {
                let name = if kind == "lambda_expression" {
                    "lambda".to_string()
                } else if matches!(
                    kind,
                    "constructor_declaration" | "compact_constructor_declaration"
                ) {
                    "<init>".to_string()
                } else if kind == "function_definition" && matches!(language, Language::Cpp) {
                    // C++ function_definition has no `name` field — walk declarator.
                    crate::index::languages::cpp::cpp_declarator_name(
                        node.child_by_field_name("declarator").unwrap_or(node),
                        source,
                    )
                    .unwrap_or_else(|| "anonymous".to_string())
                } else if matches!(
                    kind,
                    "arrow_function" | "function_expression" | "generator_function"
                ) {
                    // The name of the host, as the symbol has; never its own,
                    // which could be that of another symbol.
                    hosted
                        .get(&node.id())
                        .copied()
                        .unwrap_or("anonymous")
                        .to_string()
                } else {
                    node.child_by_field_name("name")
                        .map(|n| {
                            n.utf8_text(source.as_bytes())
                                .unwrap_or("anonymous")
                                .to_string()
                        })
                        .unwrap_or_else(|| "anonymous".to_string())
                };

                let score_root =
                    if kind == "function_definition" && matches!(language, Language::Cpp) {
                        node.child_by_field_name("body").unwrap_or(node)
                    } else {
                        node
                    };
                functions.push(SymbolComplexity {
                    name,
                    cognitive: self.calculate_cognitive(score_root, language),
                    cyclomatic: self.calculate_cyclomatic(score_root, language),
                    span: (node.start_byte(), node.end_byte()),
                });
            }

            for child in node.children(&mut cursor) {
                if matches!(language, Language::Java)
                    && crate::index::languages::java::common::skip_anonymous_or_enum_constant_body(
                        node, child,
                    )
                {
                    continue;
                }
                stack.push(child);
            }
        }

        Ok(FileComplexity {
            total_sloc,
            functions,
            ast_incomplete,
            complexity_capped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;

    #[test]
    fn cpp_branched_function_scores_above_base() {
        let source = r#"
int branched(int n) {
    int t = 0;
    if (n > 0) {
        for (int i = 0; i < n; ++i) {
            if (i % 2 == 0) {
                t += i;
            }
        }
    }
    switch (n) {
    case 0: return 1;
    default: return t;
    }
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("main.cpp"), source, Language::Cpp)
            .expect("score cpp file");
        let branched = result
            .functions
            .iter()
            .find(|f| f.name == "branched")
            .expect("branched function must not be anonymous");
        assert!(
            branched.cyclomatic > 1,
            "expected cyclomatic > 1, got {branched:?}"
        );
        assert!(
            result
                .functions
                .iter()
                .all(|f| f.name != "anonymous" || f.name == "lambda"),
            "function_definition names via declarator; got {:?}",
            result.functions
        );
    }

    #[test]
    fn cpp_function_definition_body_excludes_default_arg_ternary() {
        // Declarator ternary is outside `body`. Scoring the whole
        // function_definition counts it (cyc 3); body-scope is 2 (base + if).
        let source = r#"
int f(int x = (a ? 1 : 0)) {
    if (b) {
        return x;
    }
    return 0;
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("main.cpp"), source, Language::Cpp)
            .expect("score cpp file");
        let f = result
            .functions
            .iter()
            .find(|fn_row| fn_row.name == "f")
            .expect("function f");
        assert_eq!(
            f.cyclomatic, 2,
            "body-scope excludes default-arg ternary; got {f:?}"
        );
    }

    #[test]
    fn cpp_nested_function_definition_is_not_counted_on_outer() {
        let source = r#"
int outer() {
    class Local {
    public:
        int inner() {
            if (1) {
                for (;;) {
                    if (2) {
                        return 1;
                    }
                }
            }
            return 0;
        }
    };
    return 0;
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("main.cpp"), source, Language::Cpp)
            .expect("score cpp nested");
        let names: Vec<&str> = result.functions.iter().map(|f| f.name.as_str()).collect();
        assert!(
            names.contains(&"outer") && names.contains(&"inner"),
            "score_file must still discover nested function_definition; got {names:?}"
        );
        let outer = result
            .functions
            .iter()
            .find(|f| f.name == "outer")
            .expect("outer");
        let inner = result
            .functions
            .iter()
            .find(|f| f.name == "inner")
            .expect("inner");
        assert_eq!(
            outer.cyclomatic, 1,
            "outer must not include inner body's branches; got {outer:?} inner={inner:?}"
        );
        assert!(
            inner.cyclomatic > outer.cyclomatic,
            "inner keeps its own branches; outer={outer:?} inner={inner:?}"
        );
    }

    #[test]
    fn cpp_lambda_expression_is_scored() {
        let source = r#"
int run(int n) {
    auto f = [&](int x) {
        if (x > 0) return x;
        return 0;
    };
    return f(n);
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("main.cpp"), source, Language::Cpp)
            .expect("score");
        assert!(
            result.functions.iter().any(|f| f.name == "lambda"),
            "lambda_expression must be scored as lambda; got {:?}",
            result.functions
        );
    }

    #[test]
    fn go_function_has_nonzero_cyclomatic_and_cognitive() {
        let source = r#"
package main

func Process(x int) int {
    if x > 0 {
        for i := 0; i < x; i++ {
            if i%2 == 0 {
                return i
            }
        }
    }
    return 0
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("main.go"), source, Language::Go)
            .expect("score go file");
        let process = result
            .functions
            .iter()
            .find(|f| f.name == "Process")
            .expect("Process function scored");
        assert!(
            process.cyclomatic > 1,
            "expected cyclomatic > 1, got {}",
            process.cyclomatic
        );
        assert!(
            process.cognitive > 0,
            "expected cognitive > 0, got {}",
            process.cognitive
        );
    }

    #[test]
    fn go_func_literal_with_if_is_scored() {
        let source = r#"
package main

func Launch() {
    go func() {
        if err := work(); err != nil {
            return
        }
    }()
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("main.go"), source, Language::Go)
            .expect("score go file");
        let anon = result
            .functions
            .iter()
            .find(|f| f.name == "anonymous")
            .expect("func_literal should be scored as anonymous");
        assert!(
            anon.cyclomatic > 1,
            "func_literal with if should have cyclomatic > 1, got {}",
            anon.cyclomatic
        );
        assert!(
            anon.cognitive > 0,
            "func_literal with if should have cognitive > 0, got {}",
            anon.cognitive
        );
    }

    #[test]
    fn go_extension_is_supported_by_score_supported_path() {
        let source = "package main\nfunc F() {}\n";
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_supported_path(Utf8Path::new("pkg/main.go"), source)
            .expect("score supported path");
        match result {
            ComplexityResult::Scored(fc) => {
                assert!(!fc.functions.is_empty());
            }
            ComplexityResult::NotApplicable { reason } => {
                panic!("Go should be scored, got NotApplicable: {reason}");
            }
        }
    }

    const JAVA_CREATE: &str = r#"
package com.example;
public class User {
  public void create(boolean a, boolean b) {
    if (a && b) {
      save();
    }
  }
  private void save() {}
}
"#;

    #[test]
    fn java_create_locked_cyclomatic_and_cognitive() {
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("User.java"), JAVA_CREATE, Language::Java)
            .expect("score java");
        let create = result
            .functions
            .iter()
            .find(|f| f.name == "create")
            .expect("create");
        assert_eq!(
            create.cyclomatic, 3,
            "base + if + &&; got {create:?} functions={:?}",
            result.functions
        );
        assert_eq!(create.cognitive, 2, "if at nest 0 then &&; got {create:?}");
    }

    #[test]
    fn java_constructor_score_uses_init_name() {
        let source = r#"
package com.example;
public class User {
  public User() {
    if (true) {
      return;
    }
  }
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("User.java"), source, Language::Java)
            .expect("score ctor");
        let init = result
            .functions
            .iter()
            .find(|f| f.name == "<init>")
            .expect("<init>");
        assert!(
            init.cyclomatic >= 2,
            "constructor if must score on <init>; got {init:?} functions={:?}",
            result.functions
        );
        assert!(
            result.functions.iter().all(|f| f.name != "User"),
            "constructor must not score as class identifier; got {:?}",
            result.functions
        );
    }

    #[test]
    fn java_inner_class_if_does_not_raise_outer() {
        let source = r#"
package com.example;
public class User {
  public void create(boolean a, boolean b) {
    if (a && b) {
      save();
    }
    class Inner {
      void m() {
        if (true) {}
      }
    }
  }
  private void save() {}
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("User.java"), source, Language::Java)
            .expect("score inner");
        let create = result
            .functions
            .iter()
            .find(|f| f.name == "create")
            .expect("create");
        let inner = result
            .functions
            .iter()
            .find(|f| f.name == "m")
            .expect("inner m");
        assert_eq!(
            create.cyclomatic, 3,
            "inner if must not raise outer; create={create:?} inner={inner:?}"
        );
        assert!(
            inner.cyclomatic >= 2,
            "inner keeps its own if; inner={inner:?}"
        );
    }

    #[test]
    fn java_anonymous_class_initializer_if_does_not_raise_outer() {
        let source = r#"
package com.example;
public class User {
  public void create(boolean a, boolean b) {
    if (a && b) {
      save();
    }
    Runnable r = new Runnable() {
      {
        if (true) {}
      }
      public void run() {
        if (false) {}
      }
    };
  }
  private void save() {}
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("User.java"), source, Language::Java)
            .expect("score anon");
        let create = result
            .functions
            .iter()
            .find(|f| f.name == "create")
            .expect("create");
        assert_eq!(
            create.cyclomatic, 3,
            "anonymous class_body if must not raise outer; got {create:?} functions={:?}",
            result.functions
        );
    }

    #[test]
    fn java_anonymous_and_enum_constant_bodies_are_not_discovered() {
        let source = r#"
package com.example;
public class User {
  public void create(boolean a, boolean b) {
    if (a && b) {
      save();
    }
    Runnable r = new Runnable() {
      public void run() {
        if (false) {}
      }
    };
    class Inner {
      void m() {
        if (true) {}
      }
    }
  }
  private void save() {}
}
enum Color {
  RED {
    void run() {
      if (true) {}
    }
  };
  void run() {}
}
"#;
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_file(Utf8Path::new("User.java"), source, Language::Java)
            .expect("score java discovery");
        let create = result
            .functions
            .iter()
            .find(|f| f.name == "create")
            .expect("create");
        assert_eq!(create.cyclomatic, 3, "anonymous if must not raise create");
        let runs: Vec<_> = result
            .functions
            .iter()
            .filter(|f| f.name == "run")
            .collect();
        assert_eq!(
            runs.len(),
            1,
            "anonymous and enum-constant run bodies must not score; functions={:?}",
            result.functions
        );
        assert_eq!(
            runs[0].cyclomatic, 1,
            "the remaining run is the enum method, not the constant body; got {:?}",
            runs[0]
        );
        assert!(
            result.functions.iter().any(|f| f.name == "m"),
            "named inner method still scores; functions={:?}",
            result.functions
        );
    }

    #[test]
    fn java_extension_is_supported_by_score_supported_path() {
        let scorer = NativeComplexityScorer::new();
        let result = scorer
            .score_supported_path(Utf8Path::new("src/User.java"), JAVA_CREATE)
            .expect("score supported path");
        match result {
            ComplexityResult::Scored(fc) => {
                assert!(fc.functions.iter().any(|f| f.name == "create"));
            }
            ComplexityResult::NotApplicable { reason } => {
                panic!("Java should be scored, got NotApplicable: {reason}");
            }
        }
    }

    /// 0802: an arrow function or a function expression is scored under the name
    /// of its host.
    #[test]
    fn a_function_expression_is_scored_by_the_name_of_its_host() {
        let source = "const a = function (n) { if (n) { return 1; } return 0; };\n\
                      exports.go = function other() {};\n\
                      const b = function* () {};\n\
                      const c = (n) => (n ? 1 : 2);\n\
                      exports.d = async () => {};\n\
                      list.map((x) => x);\n\
                      list.map(function each() {});\n";
        let result = NativeComplexityScorer::new()
            .score_file(Utf8Path::new("a.js"), source, Language::TypeScript)
            .expect("score script");
        let mut names: Vec<&str> = result.functions.iter().map(|f| f.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["a", "anonymous", "b", "c", "d", "go"]);
        let a = result.functions.iter().find(|f| f.name == "a").expect("a");
        assert_eq!(a.cyclomatic, 2);
    }
}
