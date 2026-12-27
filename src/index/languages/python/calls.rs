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
    let mut scopes = Scopes::new(content);
    let root = tree.root_node();
    let above = &mut Vec::new();
    collect_py_call_edges(path, root, above, content, &mut scopes, &mut edges);
    // After all calls: a call is enough where a function also names its target.
    collect_py_value_edges(path, root, above, content, &mut scopes, &mut edges);
    Ok(edges)
}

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
                        let call_kind =
                            if name == "getattr" || bound_by_value(node, above, &name, scopes) {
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
        && !bound_by_value(node, above, name, scopes)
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
/// assigned or returned, an operand, a decorator. A place that is not listed,
/// such as a pattern or a base class, is not one.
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
            | "comparison_operator"
            // `@cached`; `@cached()` is a call.
            | "decorator" => return true,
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

/// What a scope says of one name.
#[derive(Debug, Default, Clone, Copy)]
struct Scope {
    global: bool,
    nonlocal: bool,
    function: bool,
    value: bool,
    parameter: bool,
}

/// What each scope of a file says of its names, read when first asked: reading a
/// long body again for every name is slow.
struct Scopes<'c> {
    content: &'c str,
    /// By the id of the function, lambda, loop or comprehension.
    read: HashMap<usize, HashMap<&'c str, Scope>>,
}

impl<'c> Scopes<'c> {
    fn new(content: &'c str) -> Self {
        Self {
            content,
            read: HashMap::new(),
        }
    }

    fn of(&mut self, node: tree_sitter::Node, name: &str) -> Scope {
        let content = self.content;
        self.read
            .entry(node.id())
            .or_insert_with(|| read_scope(node, content))
            .get(name)
            .copied()
            .unwrap_or_default()
    }
}

fn read_scope<'c>(node: tree_sitter::Node, content: &'c str) -> HashMap<&'c str, Scope> {
    let mut read: HashMap<&'c str, Scope> = HashMap::new();
    match node.kind() {
        "function_definition" | "lambda" => {
            if let Some(body) = node.child_by_field_name("body") {
                read_body(body, content, &mut read);
            }
            if let Some(parameters) = node.child_by_field_name("parameters") {
                for name in parameter_names(parameters, content) {
                    read.entry(name).or_default().parameter = true;
                }
            }
        }
        "for_statement" => {
            let mut names = Vec::new();
            if let Some(left) = node.child_by_field_name("left") {
                target_names(left, content, &mut names);
            }
            for name in names {
                read.entry(name).or_default().value = true;
            }
        }
        // A comprehension.
        _ => {
            let mut names = Vec::new();
            let mut cursor = node.walk();
            for clause in node.named_children(&mut cursor) {
                if clause.kind() == "for_in_clause"
                    && let Some(left) = clause.child_by_field_name("left")
                {
                    target_names(left, content, &mut names);
                }
            }
            for name in names {
                read.entry(name).or_default().value = true;
            }
        }
    }
    read
}

/// Whether an enclosing function, lambda or comprehension binds `name` as a
/// value.
fn bound_by_value(
    call: tree_sitter::Node,
    above: &[tree_sitter::Node],
    name: &str,
    scopes: &mut Scopes,
) -> bool {
    let mut child = call;
    for &node in above.iter().rev() {
        match node.kind() {
            // Outside a function too, where nothing else says what a loop binds.
            "for_statement"
                if node.child_by_field_name("body") == Some(child)
                    && scopes.of(node, name).value =>
            {
                return true;
            }
            "function_definition" | "lambda" if node.child_by_field_name("body") == Some(child) => {
                let scope = scopes.of(node, name);
                // `global` names the module's, and a `def` is a function.
                if scope.global || scope.function {
                    return false;
                }
                if (scope.value && !scope.nonlocal) || scope.parameter {
                    return true;
                }
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression"
                if scopes.of(node, name).value =>
            {
                return true;
            }
            _ => {}
        }
        child = node;
    }
    false
}

/// Add what the body of one function says of its names.
fn read_body<'c>(node: tree_sitter::Node, content: &'c str, read: &mut HashMap<&'c str, Scope>) {
    let text = |n: tree_sitter::Node| n.utf8_text(content.as_bytes()).ok();
    let mut values = Vec::new();
    let mut bind = |field: &str| {
        if let Some(target) = node.child_by_field_name(field) {
            target_names(target, content, &mut values);
        }
    };
    match node.kind() {
        // Scopes of their own.
        "function_definition" | "class_definition" => {
            if let Some(name) = node.child_by_field_name("name").and_then(text) {
                read.entry(name).or_default().function = true;
            }
            return;
        }
        "lambda"
        | "list_comprehension"
        | "set_comprehension"
        | "dictionary_comprehension"
        | "generator_expression" => return,
        "global_statement" | "nonlocal_statement" => {
            let mut cursor = node.walk();
            for name in node.named_children(&mut cursor).filter_map(text) {
                let scope = read.entry(name).or_default();
                if node.kind() == "global_statement" {
                    scope.global = true;
                } else {
                    scope.nonlocal = true;
                }
            }
        }
        "assignment" | "augmented_assignment" | "for_statement" => bind("left"),
        "named_expression" => bind("name"),
        // `with .. as name` and `except .. as name`.
        "as_pattern" | "except_clause" => bind("alias"),
        _ => {}
    }
    for name in values {
        read.entry(name).or_default().value = true;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        read_body(child, content, read);
    }
}

/// Add the names that an assignment target binds; `a.name` and `a[name]` do not.
fn target_names<'c>(node: tree_sitter::Node, content: &'c str, names: &mut Vec<&'c str>) {
    match node.kind() {
        "identifier" => names.extend(node.utf8_text(content.as_bytes()).ok()),
        "attribute" | "subscript" => {}
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                target_names(child, content, names);
            }
        }
    }
}

fn parameter_names<'c>(parameters: tree_sitter::Node, content: &'c str) -> Vec<&'c str> {
    let mut names = Vec::new();
    let mut cursor = parameters.walk();
    for parameter in parameters.named_children(&mut cursor) {
        let target = match parameter.kind() {
            "default_parameter" | "typed_default_parameter" => {
                parameter.child_by_field_name("name")
            }
            "typed_parameter" => parameter.named_child(0),
            _ => Some(parameter),
        };
        if let Some(target) = target {
            target_names(target, content, &mut names);
        }
    }
    names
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

    /// The rows of `load` in `content`: its calls, then where it is handed over.
    fn load_rows(content: &str) -> Vec<&'static str> {
        extract_calls(Path::new("test.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.callee_name == "load")
            .map(|e| match e.call_kind {
                _ if e.evidence.starts_with("value:") => "value",
                CallKind::Dynamic => "local",
                _ => "plain",
            })
            .collect()
    }

    /// 0797: what each kind of scope binds, also after it was read for one name.
    #[test]
    fn every_shape_of_a_scope_keeps_its_answer() {
        // Bound: the call is one of a value, and `g(load)` has no row.
        const LOCAL: &[&str] = &["local"];
        const FREE: &[&str] = &["plain", "value"];
        /// A body of `def run():`, one statement to a line.
        fn run(body: &str) -> String {
            format!("def run():\n    {}\n", body.replace('\n', "\n    "))
        }
        const USE: &str = "load()\ng(load)";
        for (parameters, expected) in [
            ("load", LOCAL),
            ("load=1", LOCAL),
            ("load: F", LOCAL),
            ("load: F = x", LOCAL),
            ("*load", LOCAL),
            ("**load", LOCAL),
            ("a: load", FREE),
        ] {
            let content = format!("def run({parameters}):\n    load()\n    g(load)\n");
            assert_eq!(load_rows(&content), expected, "{content}");
        }
        for (before, expected) in [
            ("a, load = m()", LOCAL),
            ("load += 1", LOCAL),
            ("self.load = 1", FREE),
            ("x[load] = 1", FREE),
            ("load[0] = 1", FREE),
            ("for load in a():\n    pass", LOCAL),
            ("with open(p) as load:\n    pass", LOCAL),
            ("try:\n    pass\nexcept E as load:\n    pass", LOCAL),
            ("if (load := m()):\n    pass", LOCAL),
            ("global load\nload = 1", FREE),
            ("load = 1\ndef load():\n    pass", FREE),
            ("load = 1\nclass load:\n    pass", FREE),
            ("class C:\n    load = 1", FREE),
            ("[x for load in a()]", FREE),
            ("[x for x in a() if (load := x)]", FREE),
            ("f = lambda: (load := 1)", FREE),
            ("import load", FREE),
        ] {
            let content = run(&format!("{before}\n{USE}"));
            assert_eq!(load_rows(&content), expected, "{content}");
        }
        for (content, expected) in [
            (run(&format!("{USE}\nload = 1")), LOCAL),
            (
                "def run(x=load):\n    load()\n    g(load)\n".to_string(),
                &["plain", "value", "value"][..],
            ),
            (
                run("def inner():\n    nonlocal load\n    load = 1\n    load()\n    g(load)"),
                FREE,
            ),
            (
                run("load = 1\ndef inner():\n    nonlocal load\n    load()\n    g(load)"),
                LOCAL,
            ),
            (
                "def run(load):\n    def inner():\n        load()\n        g(load)\n".to_string(),
                LOCAL,
            ),
            (
                "def run(load):\n    def load():\n        pass\n    load()\n    g(load)\n"
                    .to_string(),
                FREE,
            ),
            (run("[load() for load in a()]"), LOCAL),
            (run("{load: load() for load in a()}"), LOCAL),
            (run("(load() for x in a() for load in x)"), LOCAL),
            (run("[load() for a, load in x]"), LOCAL),
            (run("return lambda: load()"), &["plain"][..]),
            ("f = lambda load: load()\n".to_string(), LOCAL),
            ("load = 1\nload()\n".to_string(), &["plain"][..]),
        ] {
            assert_eq!(load_rows(&content), expected, "{content}");
        }
    }

    #[test]
    fn a_long_flat_function_is_read() {
        let body: String = (0..3_000)
            .map(|i| format!("    v{i} = make()\n    g(v{i}, w{i})\n"))
            .collect();
        let content = format!("def run():\n{body}");
        let edges = extract_calls(Path::new("test.py"), &content, &[]).unwrap();
        // Two calls and the one unbound name of each pair.
        assert_eq!(edges.len(), 9_000);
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
            (
                "@f\ndef run():\n    pass\n\nclass C:\n    @g\n    @a.h\n    def m(self):\n        pass\n",
                &["f", "g"],
            ),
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
            "class C(Base):\n    pass\n",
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
