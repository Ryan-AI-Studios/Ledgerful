use crate::index::call_graph::{CallEdge, CallKind, ResolutionStatus, VALUE_EVIDENCE};
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::collections::HashMap;
use std::path::Path;
use tree_sitter::Parser;

pub fn extract_calls(path: &Path, content: &str, _symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    let mut parser = Parser::new();
    let language = tree_sitter_python::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let mut edges = Vec::new();
    collect_py_call_edges(
        path,
        tree.root_node(),
        &mut Vec::new(),
        content,
        &mut Scopes::new(),
        &mut edges,
    );
    // After all calls: a call is enough where a function also names its target.
    collect_py_value_edges(
        path,
        tree.root_node(),
        &mut Vec::new(),
        content,
        &mut Scopes::new(),
        &mut edges,
    );
    Ok(edges)
}

/// What each function body says of each name that was called in it: reading a
/// long body again for every call is slow.
type Scopes = HashMap<(usize, String), Scope>;

/// `above` holds the nodes above `node`, the root first; see
/// [`crate::index::syntax_tree::nodes_above`] for why the walk carries them.
fn collect_py_call_edges<'t>(
    path: &Path,
    node: tree_sitter::Node<'t>,
    above: &mut Vec<tree_sitter::Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
) {
    let kind = node.kind();

    if kind == "call" {
        let caller_name = find_py_enclosing_function(node, above, content);
        // In Python tree-sitter, a call node's first child is the function being called.
        let callee_node = node.child(0);
        if let Some(callee) = callee_node {
            match callee.kind() {
                "identifier" => {
                    let name = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() {
                        // Check if this is a known dynamic-dispatch pattern like getattr()
                        // A parameter or local variable of the name is a
                        // value: the call is never linked.
                        let call_kind = if name == "getattr"
                            || bound_by_value(node, above, &name, content, scopes)
                        {
                            CallKind::Dynamic
                        } else {
                            CallKind::Direct
                        };
                        let resolution_status = if call_kind == CallKind::Dynamic {
                            ResolutionStatus::Unresolved
                        } else {
                            ResolutionStatus::Resolved
                        };
                        let confidence = call_kind.default_confidence();
                        let evidence = format!("call_expr:{name}()");
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name: name,
                            callee_file: None,
                            call_kind,
                            resolution_status,
                            confidence,
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
                "attribute" => {
                    // e.g. obj.method() / json.loads() — store dotted receiver.field
                    // so external members do not false-resolve to bare local names.
                    let callee_name =
                        super::common::extract_py_attribute_qualified(callee, content);
                    if !callee_name.is_empty() {
                        let full_text =
                            node.utf8_text(content.as_bytes()).unwrap_or("").to_string();
                        let evidence = format!("method_call:{full_text}");
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name,
                            callee_file: None,
                            call_kind: CallKind::MethodCall,
                            resolution_status: ResolutionStatus::Resolved,
                            confidence: CallKind::MethodCall.default_confidence(),
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
                _ => {
                    // Unrecognized pattern (e.g. subscript, lambda invocation)
                    let text = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !text.is_empty() {
                        let evidence = format!("dynamic:{text}");
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name: text,
                            callee_file: None,
                            call_kind: CallKind::Dynamic,
                            resolution_status: ResolutionStatus::Unresolved,
                            confidence: CallKind::Dynamic.default_confidence(),
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
            }
        }
    }

    // Recurse into children
    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_py_call_edges(path, child, above, content, scopes, edges);
    }
    above.pop();
}

/// The names that stand as a value in a function, such as `parse` of
/// `map(parse, rows)` (0797). Which of them are functions is for the resolver.
fn collect_py_value_edges<'t>(
    path: &Path,
    node: tree_sitter::Node<'t>,
    above: &mut Vec<tree_sitter::Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
) {
    // In an annotation `A | B` reads like an operator.
    if node.kind() == "type" {
        return;
    }
    if node.kind() == "identifier"
        && is_value_position(node, above)
        && let Ok(name) = node.utf8_text(content.as_bytes())
        && !bound_by_value(node, above, name, content, scopes)
    {
        edges.push(CallEdge {
            caller_name: find_py_enclosing_function(node, above, content),
            caller_file: path.to_path_buf(),
            callee_name: name.to_string(),
            callee_file: None,
            call_kind: CallKind::Direct,
            resolution_status: ResolutionStatus::Resolved,
            confidence: CallKind::Direct.default_confidence(),
            evidence: format!("{VALUE_EVIDENCE}{name}"),
            self_type: None,
            args: None,
            at: Some(node.start_byte()),
        });
    }

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_py_value_edges(path, child, above, content, scopes, edges);
    }
    above.pop();
}

/// Whether the expression `node` is handed on: an argument, an item, what is
/// assigned or returned, an operand. A place that is not listed, such as a
/// pattern, a decorator or a base class, is not one.
fn is_value_position<'t>(mut node: tree_sitter::Node<'t>, above: &[tree_sitter::Node<'t>]) -> bool {
    for (at, &parent) in above.iter().enumerate().rev() {
        let is = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            // `(f)`, `await f` and `return a, b` stand where the whole stands.
            "parenthesized_expression" | "await" | "expression_list" => {}
            "argument_list" => {
                return above[..at]
                    .last()
                    .is_none_or(|p| p.kind() != "class_definition");
            }
            "list"
            | "tuple"
            | "set"
            | "return_statement"
            | "yield"
            | "boolean_operator"
            | "binary_operator"
            | "comparison_operator" => return true,
            "keyword_argument"
            | "default_parameter"
            | "typed_default_parameter"
            | "named_expression"
            | "pair" => return is("value"),
            "assignment" | "augmented_assignment" => return is("right"),
            "lambda" | "list_comprehension" | "set_comprehension" | "generator_expression" => {
                return is("body");
            }
            // `a if condition else b`
            "conditional_expression" => {
                let mut cursor = parent.walk();
                let condition = parent
                    .named_children(&mut cursor)
                    .filter(|c| !c.is_extra())
                    .nth(1);
                return condition != Some(node);
            }
            _ => return false,
        }
        node = parent;
    }
    false
}

/// Whether an enclosing function, lambda or comprehension binds `name` as a
/// value.
fn bound_by_value(
    call: tree_sitter::Node,
    above: &[tree_sitter::Node],
    name: &str,
    content: &str,
    scopes: &mut Scopes,
) -> bool {
    let mut child = call;
    for &node in above.iter().rev() {
        match node.kind() {
            // Outside a function too, where nothing else says what a loop binds.
            "for_statement"
                if node.child_by_field_name("body") == Some(child)
                    && node
                        .child_by_field_name("left")
                        .is_some_and(|left| target_binds(left, name, content)) =>
            {
                return true;
            }
            "function_definition" | "lambda" if node.child_by_field_name("body") == Some(child) => {
                let scope = *scopes
                    .entry((child.id(), name.to_string()))
                    .or_insert_with(|| {
                        let mut scope = Scope::default();
                        scope.read(child, name, content);
                        scope
                    });
                // `global` names the module's, and a `def` is a function.
                if scope.global || scope.function {
                    return false;
                }
                if (scope.value && !scope.nonlocal)
                    || node
                        .child_by_field_name("parameters")
                        .is_some_and(|p| parameters_bind(p, name, content))
                {
                    return true;
                }
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                let mut cursor = node.walk();
                let bound = node.named_children(&mut cursor).any(|c| {
                    c.kind() == "for_in_clause"
                        && c.child_by_field_name("left")
                            .is_some_and(|left| target_binds(left, name, content))
                });
                if bound {
                    return true;
                }
            }
            _ => {}
        }
        child = node;
    }
    false
}

/// What the body of one function says of a name.
#[derive(Default, Clone, Copy)]
struct Scope {
    global: bool,
    nonlocal: bool,
    function: bool,
    value: bool,
}

impl Scope {
    fn read(&mut self, node: tree_sitter::Node, name: &str, content: &str) {
        let is_name = |n: tree_sitter::Node| n.utf8_text(content.as_bytes()) == Ok(name);
        let binds = |field: &str| {
            node.child_by_field_name(field)
                .is_some_and(|target| target_binds(target, name, content))
        };
        match node.kind() {
            // Scopes of their own.
            "function_definition" | "class_definition" => {
                self.function |= node.child_by_field_name("name").is_some_and(is_name);
                return;
            }
            "lambda"
            | "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => return,
            "global_statement" | "nonlocal_statement" => {
                let mut cursor = node.walk();
                let listed = node.named_children(&mut cursor).any(is_name);
                if node.kind() == "global_statement" {
                    self.global |= listed;
                } else {
                    self.nonlocal |= listed;
                }
            }
            "assignment" | "augmented_assignment" | "for_statement" => self.value |= binds("left"),
            "named_expression" => self.value |= binds("name"),
            // `with .. as name` and `except .. as name`.
            "as_pattern" | "except_clause" => self.value |= binds("alias"),
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.read(child, name, content);
        }
    }
}

/// Whether an assignment target binds `name`; `a.name` and `a[name]` do not.
fn target_binds(node: tree_sitter::Node, name: &str, content: &str) -> bool {
    match node.kind() {
        "identifier" => node.utf8_text(content.as_bytes()) == Ok(name),
        "attribute" | "subscript" => false,
        _ => {
            let mut cursor = node.walk();
            node.named_children(&mut cursor)
                .any(|c| target_binds(c, name, content))
        }
    }
}

fn parameters_bind(parameters: tree_sitter::Node, name: &str, content: &str) -> bool {
    let mut cursor = parameters.walk();
    parameters.named_children(&mut cursor).any(|parameter| {
        let target = match parameter.kind() {
            "default_parameter" | "typed_default_parameter" => {
                parameter.child_by_field_name("name")
            }
            "typed_parameter" => parameter.named_child(0),
            _ => Some(parameter),
        };
        target.is_some_and(|t| target_binds(t, name, content))
    })
}

/// Walk up the tree to find the nearest enclosing function_definition and return its name.
fn find_py_enclosing_function(
    _node: tree_sitter::Node,
    above: &[tree_sitter::Node],
    content: &str,
) -> String {
    for parent in above.iter().rev() {
        if parent.kind() == "function_definition" {
            let mut cursor = parent.walk();
            for child in parent.children(&mut cursor) {
                if child.kind() == "identifier" {
                    return child
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                }
            }
        }
    }
    "<module>".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::call_graph::{CallKind, ResolutionStatus};
    use std::path::Path;

    /// The kinds of the calls of `load` in `content`, in order.
    fn load_calls(content: &str) -> Vec<CallKind> {
        extract_calls(Path::new("test.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.callee_name == "load")
            .map(|e| e.call_kind)
            .collect()
    }

    #[test]
    fn a_call_of_a_parameter_or_local_is_a_call_of_a_value() {
        for content in [
            "def test_x(load):\n    load()\n",
            "def run(a, load=None):\n    load()\n",
            "def run(*, load: int = 1):\n    load()\n",
            "def run():\n    load = make()\n    load()\n",
            "def run():\n    a, load = make()\n    load()\n",
            "def run():\n    for load in all():\n        load()\n",
            "def run():\n    with open(p) as load:\n        load()\n",
            "def run(load):\n    def inner():\n        load()\n",
            "f = lambda load: load()\n",
            "x = [load() for load in all()]\n",
        ] {
            assert_eq!(load_calls(content), [CallKind::Dynamic], "{content}");
        }
    }

    #[test]
    fn a_call_that_no_local_reaches_stays_a_plain_call() {
        for content in [
            "def run():\n    load()\n",
            "load = 1\ndef run():\n    load()\n",
            "def run():\n    global load\n    load = make()\n    load()\n",
            "def run():\n    def load():\n        pass\n    load()\n",
            "def run():\n    self.load = 1\n    load()\n",
            "def run(a=load()):\n    pass\n",
            "def other(load):\n    pass\ndef run():\n    load()\n",
        ] {
            assert_eq!(load_calls(content), [CallKind::Direct], "{content}");
        }
    }

    /// What `content` hands over by name, in the order of the text.
    fn values(content: &str) -> Vec<String> {
        extract_calls(Path::new("test.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter_map(|e| e.evidence.strip_prefix("value:").map(str::to_string))
            .collect()
    }

    /// 0797: every place where a function can be handed over by name.
    #[test]
    fn a_name_that_stands_as_a_value_is_read() {
        for (content, expected) in [
            ("def run():\n    g(f, key=h, *a)\n", &["f", "h"][..]),
            (
                "def run():\n    x = {\"k\": f}\n    y = [g, (h, i), {j}]\n",
                &["f", "g", "h", "i", "j"],
            ),
            (
                "def run(a=f):\n    b = g\n    b += h\n    if (n := k):\n        return m, o\n",
                &["f", "g", "h", "k", "m", "o"],
            ),
            ("def run():\n    return x if c else y\n", &["x", "y"]),
            ("def run():\n    return lambda: f\n", &["f"]),
            (
                "def run():\n    z = a or b\n    w = c + d\n",
                &["a", "b", "c", "d"],
            ),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    /// 0798: outside a function a value is read by the same rules.
    #[test]
    fn a_value_outside_any_function_is_read() {
        for (content, expected) in [
            ("handlers = [f]\n", &["f"][..]),
            ("class C(Base):\n    h = f\n", &["f"]),
            (
                "app.add_url_rule(path, view_func=index)\n",
                &["path", "index"],
            ),
            ("x: A | B = None\n", &[]),
            ("for f in all():\n    g(f)\n", &[]),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    #[test]
    fn a_name_that_is_no_value_of_a_function_is_not_read() {
        for content in [
            "def run(f):\n    g(f)\n",
            "def run():\n    f = make()\n    g(f)\n",
            "def run():\n    [g(f) for f in all()]\n",
            "def run():\n    a.f\n    f.g()\n    f[0]\n    if f:\n        pass\n",
            "def run():\n    x: A | B = 1\n",
            "@dec\ndef run():\n    pass\nclass C(Base):\n    pass\n",
            "def run():\n    import f\n    from m import g\n    class D(Base):\n        pass\n",
            "def run():\n    g(name=1)\n",
        ] {
            assert_eq!(values(content), Vec::<String>::new(), "{content}");
        }
    }

    #[test]
    fn test_extract_calls_function() {
        let content = r#"
def helper():
    return 42

def caller():
    return helper()
"#;

        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let direct: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::Direct && e.callee_name == "helper")
            .collect();
        assert!(!direct.is_empty(), "should find a DIRECT call to helper");
        assert_eq!(direct[0].caller_name, "caller");
        assert_eq!(direct[0].resolution_status, ResolutionStatus::Resolved);
    }

    #[test]
    fn test_extract_calls_method() {
        let content = r#"
class Service:
    def process(self):
        pass

def caller():
    s = Service()
    s.process()
"#;

        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let method: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::MethodCall && e.callee_name == "s.process")
            .collect();
        assert!(
            !method.is_empty(),
            "should find a METHOD_CALL to s.process (dotted form)"
        );
    }

    #[test]
    fn test_extract_calls_external_member_dotted() {
        // DoD-9: json.loads must be stored as dotted form, not bare "loads".
        let content = r#"
def caller():
    return json.loads(x)
"#;
        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let loads: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "json.loads")
            .collect();
        assert!(
            !loads.is_empty(),
            "should store callee as json.loads, got: {:?}",
            edges.iter().map(|e| &e.callee_name).collect::<Vec<_>>()
        );
        assert!(
            edges.iter().all(|e| e.callee_name != "loads"),
            "must not store bare loads"
        );
    }

    /// R1-07: extract `json.loads` + resolve with same-file Function `loads` → Unresolved.
    #[test]
    fn e2e_extract_json_loads_resolve_same_file_function_unresolved() {
        use crate::index::call_graph::ResolutionStatus;
        use crate::index::resolve::{
            ResolveCandidate, ResolveInput, build_resolve_maps, resolve_callee,
        };

        let content = r#"
def loads(x):
    return x

def caller():
    return json.loads(x)
"#;
        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let callee = edges
            .iter()
            .find(|e| e.callee_name.contains("loads") && e.caller_name == "caller")
            .expect("caller→loads edge");
        assert_eq!(callee.callee_name, "json.loads");

        let (by_bare, by_qn) = build_resolve_maps(vec![ResolveCandidate {
            symbol_id: 1,
            file_id: 10,
            symbol_name: "loads".to_string(),
            qualified_name: "loads".to_string(),
            symbol_kind: "Function".to_string(),
        }]);
        let bindings = std::collections::HashMap::new();
        let modules = std::collections::HashMap::new();
        let r = resolve_callee(ResolveInput {
            callee_name: &callee.callee_name,
            caller_file_id: 10,
            candidates_by_bare_name: &by_bare,
            candidates_by_qualified: &by_qn,
            caller_module_path: None,
            caller_bindings: &bindings,
            module_path_by_file: &modules,
            rust_method_call: None,
            files: &std::collections::HashMap::new(),
            imports: None,
            reach: None,
        });
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);
    }

    #[test]
    fn test_extract_calls_dynamic_dispatch() {
        let content = r#"
def caller():
    fn = getattr(obj, "method_name")
    fn()
"#;

        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let getattr_edge: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "getattr" && e.call_kind == CallKind::Dynamic)
            .collect();
        assert!(
            !getattr_edge.is_empty(),
            "should find a DYNAMIC call to getattr"
        );
    }
}
