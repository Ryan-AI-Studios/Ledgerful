use super::attribute_uses::{Named, named_by_attribute};
use super::macro_calls::{is_macro_name, parse_with_macros};
use super::symbols::{qualify_impl_method, qualify_trait_method};
use crate::index::call_graph::{CallEdge, CallKind, ResolutionStatus, VALUE_EVIDENCE};
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::collections::HashMap;
use std::path::Path;
use tree_sitter::{Node, Parser};

pub fn extract_calls(path: &Path, content: &str, _symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    let mut parser = Parser::new();
    let language = tree_sitter_rust::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let tree = parse_with_macros(&mut parser, content, &tree).unwrap_or(tree);
    let mut edges = Vec::new();
    let mut scopes = Scopes::new(content);
    let root = tree.root_node();
    let above = &mut Vec::new();
    collect_call_edges(path, root, above, content, &mut scopes, &mut edges);
    // After all calls: a call is enough where a function also names its target.
    collect_value_edges(path, root, above, content, &mut scopes, &mut edges);
    Ok(edges)
}

/// `above` holds the nodes above `node`, the root first; see
/// [`crate::index::syntax_tree::Surroundings`] for why the walk carries them.
fn collect_call_edges<'t>(
    path: &Path,
    node: Node<'t>,
    above: &mut Vec<Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
) {
    let kind = node.kind();

    if kind == "call_expression" {
        let caller_name = find_enclosing_function(above, content);
        // Type arguments do not change what is called: `x.get::<T>()` is read
        // as `x.get()`, and `size_of::<T>()` as `size_of()`.
        let callee_node = node.child(0).map(|callee| match callee.kind() {
            "generic_function" => callee.child_by_field_name("function").unwrap_or(callee),
            _ => callee,
        });
        if let Some(callee) = callee_node.filter(|c| !is_macro_name(content, c.end_byte())) {
            match callee.kind() {
                "identifier" => {
                    let name = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() {
                        let evidence = format!("call_expr:{}()", name);
                        // A call of a parameter or a local variable is kept
                        // for its name and never linked.
                        let (call_kind, resolution_status) =
                            if bound_by_value(node, above, &name, scopes) {
                                (CallKind::Dynamic, ResolutionStatus::Unresolved)
                            } else {
                                (CallKind::Direct, ResolutionStatus::Resolved)
                            };
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name: name,
                            callee_file: None,
                            resolution_status,
                            confidence: call_kind.default_confidence(),
                            call_kind,
                            evidence,
                            self_type: None,
                            args: argument_count(node),
                            at: Some(node.start_byte()),
                        });
                    }
                }
                "method_call_expression" | "field_expression" => {
                    let callee_name = extract_method_call_name(callee, content);
                    if !callee_name.is_empty() {
                        let full_text =
                            node.utf8_text(content.as_bytes()).unwrap_or("").to_string();
                        let evidence = format!("method_call:{}", full_text);
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name,
                            callee_file: None,
                            call_kind: CallKind::MethodCall,
                            resolution_status: ResolutionStatus::Resolved,
                            confidence: CallKind::MethodCall.default_confidence(),
                            evidence,
                            self_type: self_receiver_type(callee, above, content),
                            args: argument_count(node),
                            at: Some(node.start_byte()),
                        });
                    }
                }
                "scoped_identifier" => {
                    // Store dotted form (Foo::new → Foo.new) so the shared
                    // resolver can hit qualified_name; evidence keeps original.
                    let name = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() {
                        let dotted = dotted_path(callee, content);
                        let evidence = format!("call_expr:{}", name);
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name: dotted,
                            callee_file: None,
                            call_kind: CallKind::Direct,
                            resolution_status: ResolutionStatus::Resolved,
                            confidence: CallKind::Direct.default_confidence(),
                            evidence,
                            self_type: self_path_type(callee, above, content),
                            args: argument_count(node),
                            at: Some(node.start_byte()),
                        });
                    }
                }
                _ => {
                    let text = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !text.is_empty() {
                        let evidence = format!("dynamic:{}", text);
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

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_call_edges(path, child, above, content, scopes, edges);
    }
    above.pop();
}

/// The names and paths that stand as a value, such as the `f` of `map_err(f)`
/// (0797), also outside any function (0798), and in an attribute that names a
/// function (0807). Which of them are functions is for the resolver.
fn collect_value_edges<'t>(
    path: &Path,
    node: Node<'t>,
    above: &mut Vec<Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
) {
    if matches!(node.kind(), "identifier" | "scoped_identifier")
        && is_value_position(node, above)
        && let Some(edge) = value_edge(path, node, above, content, scopes)
    {
        edges.push(edge);
    }

    above.push(node);
    let mut cursor = node.walk();
    // An attribute stands beside what it is on, which comes after it.
    let mut attributes = Vec::new();
    for child in node.children(&mut cursor) {
        if child.kind() == "attribute_item" {
            attributes.push(child);
        } else if !child.is_extra() {
            for attribute in attributes.drain(..) {
                let owner = type_around(child, above, content);
                for named in named_by_attribute(attribute, content) {
                    edges.push(attribute_edge(path, named, owner, above, content));
                }
            }
        }
        collect_value_edges(path, child, above, content, scopes, edges);
    }
    above.pop();
}

/// `None` for a parameter or a local variable.
fn value_edge(
    path: &Path,
    node: Node,
    above: &[Node],
    content: &str,
    scopes: &mut Scopes,
) -> Option<CallEdge> {
    let text = node.utf8_text(content.as_bytes()).ok()?;
    if node.kind() == "identifier" && bound_by_value(node, above, text, scopes) {
        return None;
    }
    Some(CallEdge {
        caller_name: find_enclosing_function(above, content),
        caller_file: path.to_path_buf(),
        callee_name: dotted_path(node, content),
        callee_file: None,
        call_kind: CallKind::Direct,
        resolution_status: ResolutionStatus::Resolved,
        confidence: CallKind::Direct.default_confidence(),
        evidence: format!("{VALUE_EVIDENCE}{text}"),
        self_type: self_path_type(node, above, content),
        args: None,
        at: Some(node.start_byte()),
    })
}

/// The type that `Self` is in an attribute on `item` or inside it.
fn type_around<'t, 'c>(item: Node<'t>, above: &[Node<'t>], content: &'c str) -> Option<&'c str> {
    let owner = std::iter::once(&item)
        .chain(above.iter().rev())
        .find(|node| matches!(node.kind(), "struct_item" | "enum_item" | "union_item"))?;
    let name = owner.child_by_field_name("name")?;
    name.utf8_text(content.as_bytes()).ok()
}

/// A function that an attribute names is handed to the code that is derived
/// from it, so its edge is that of a value.
fn attribute_edge(
    path: &Path,
    named: Named,
    owner: Option<&str>,
    above: &[Node],
    content: &str,
) -> CallEdge {
    let own = named
        .path
        .strip_prefix("Self::")
        .is_some_and(|name| !name.contains("::"));
    CallEdge {
        caller_name: find_enclosing_function(above, content),
        caller_file: path.to_path_buf(),
        callee_name: named.path.replace("::", "."),
        callee_file: None,
        call_kind: CallKind::Direct,
        resolution_status: ResolutionStatus::Resolved,
        confidence: CallKind::Direct.default_confidence(),
        evidence: format!("{VALUE_EVIDENCE}{}", named.path),
        self_type: owner.filter(|_| own).map(str::to_string),
        args: None,
        at: Some(named.at),
    }
}

/// Whether the expression `node` is handed on: an argument, a field, an item,
/// what is assigned or returned, an operand. A place that is not listed, such
/// as a pattern or the tokens of a macro, is not one.
fn is_value_position<'t>(mut node: Node<'t>, above: &[Node<'t>]) -> bool {
    for &parent in above.iter().rev() {
        let is = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            // `&f`, `(f)`, `f as T` and `f::<T>` stand where the whole stands.
            "parenthesized_expression" | "reference_expression" => {}
            "type_cast_expression" if is("value") => {}
            "generic_function" if is("function") => {}
            "arguments"
            | "tuple_expression"
            | "shorthand_field_initializer"
            | "return_expression"
            | "break_expression"
            | "yield_expression"
            // Only the last expression of a block stands in it without a `;`.
            | "block" => return true,
            "array_expression" => return !is("length"),
            "field_initializer" | "let_declaration" | "const_item" | "static_item"
            | "match_arm" => return is("value"),
            "assignment_expression" => return is("right"),
            "binary_expression" => return is("left") || is("right"),
            "closure_expression" => return is("body"),
            _ => return false,
        }
        node = parent;
    }
    false
}

/// The number of arguments of a call as written; `None` when a `cfg` or a
/// syntax error makes it unsure.
fn argument_count(call: Node) -> Option<usize> {
    let list = call.child_by_field_name("arguments")?;
    if list.has_error() {
        return None;
    }
    let mut cursor = list.walk();
    let mut count = 0;
    for child in list.named_children(&mut cursor) {
        match child.kind() {
            "line_comment" | "block_comment" => {}
            "attribute_item" => return None,
            _ => count += 1,
        }
    }
    Some(count)
}

/// What a scope says of one name.
#[derive(Debug, Default, Clone, Copy)]
struct Bound {
    /// Where the first binding of the name ends; 0 where the place says nothing.
    binding_end: Option<usize>,
    /// A `fn` of the name stands in the block.
    function: bool,
}

/// What each scope of a file binds, read when first asked: reading a long block
/// again for every name is slow.
struct Scopes<'c> {
    content: &'c str,
    /// By the id of the scope node.
    read: HashMap<usize, HashMap<&'c str, Bound>>,
}

impl<'c> Scopes<'c> {
    fn new(content: &'c str) -> Self {
        Self {
            content,
            read: HashMap::new(),
        }
    }

    fn bound(&mut self, scope: Node, name: &str) -> Bound {
        let content = self.content;
        self.read
            .entry(scope.id())
            .or_insert_with(|| read_scope(scope, content))
            .get(name)
            .copied()
            .unwrap_or_default()
    }
}

/// The names that the scope `node` binds itself.
fn read_scope<'c>(node: Node, content: &'c str) -> HashMap<&'c str, Bound> {
    let mut read: HashMap<&'c str, Bound> = HashMap::new();
    let field = |name| node.child_by_field_name(name);
    match node.kind() {
        "block" => {
            let mut cursor = node.walk();
            for statement in node.named_children(&mut cursor) {
                match statement.kind() {
                    "let_declaration" => {
                        if let Some(pattern) = statement.child_by_field_name("pattern") {
                            bind(&mut read, pattern, statement.end_byte(), content);
                        }
                    }
                    "function_item" => {
                        if let Some(name) = statement
                            .child_by_field_name("name")
                            .and_then(|n| n.utf8_text(content.as_bytes()).ok())
                        {
                            read.entry(name).or_default().function = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        "function_item" | "closure_expression" => {
            if let Some(parameters) = field("parameters") {
                bind(&mut read, parameters, 0, content);
            }
        }
        "for_expression" | "match_arm" => {
            if let Some(pattern) = field("pattern") {
                bind(&mut read, pattern, 0, content);
            }
        }
        // A condition without `let` binds nothing.
        "if_expression" | "while_expression" => {
            if let Some(condition) = field("condition")
                && matches!(condition.kind(), "let_condition" | "let_chain")
            {
                bind(&mut read, condition, 0, content);
            }
        }
        // A later condition of `if let .. && ..`.
        "let_chain" => {
            let mut cursor = node.walk();
            for condition in node.named_children(&mut cursor) {
                if condition.kind() == "let_condition"
                    && let Some(pattern) = condition.child_by_field_name("pattern")
                {
                    bind(&mut read, pattern, condition.end_byte(), content);
                }
            }
        }
        _ => {}
    }
    read
}

/// Note that the names of `pattern` are bound from `end` on.
fn bind<'c>(read: &mut HashMap<&'c str, Bound>, pattern: Node, end: usize, content: &'c str) {
    let mut names = Vec::new();
    pattern_names(pattern, content, &mut names);
    for name in names {
        let first = &mut read.entry(name).or_default().binding_end;
        *first = Some(first.map_or(end, |other| other.min(end)));
    }
}

/// Whether a parameter or a local variable of this name is in scope at `call`.
/// A nested `fn` is a function, and it sees no local of the function around it.
fn bound_by_value(call: Node, above: &[Node], name: &str, scopes: &mut Scopes) -> bool {
    let mut child = call;
    for &node in above.iter().rev() {
        let came_from = |field: &str| node.child_by_field_name(field) == Some(child);
        let bound = match node.kind() {
            "block" => {
                let found = scopes.bound(node, name);
                // Only a `let` that ends before the call: `let x = x();` calls
                // the outer `x`.
                if found
                    .binding_end
                    .is_some_and(|end| end <= child.start_byte())
                {
                    return true;
                }
                if found.function {
                    return false;
                }
                false
            }
            "function_item" => return scopes.bound(node, name).binding_end.is_some(),
            // The guard of the arm sees the pattern too.
            "closure_expression" | "match_arm" => scopes.bound(node, name).binding_end.is_some(),
            "for_expression" | "while_expression" => {
                came_from("body") && scopes.bound(node, name).binding_end.is_some()
            }
            "if_expression" => {
                came_from("consequence") && scopes.bound(node, name).binding_end.is_some()
            }
            "let_chain" => scopes
                .bound(node, name)
                .binding_end
                .is_some_and(|end| end <= child.start_byte()),
            _ => false,
        };
        if bound {
            return true;
        }
        child = node;
    }
    false
}

/// Add the names that the pattern, parameter list or `let` condition binds.
fn pattern_names<'c>(node: Node, content: &'c str, names: &mut Vec<&'c str>) {
    match node.kind() {
        "identifier" | "shorthand_field_identifier" => {
            names.extend(node.utf8_text(content.as_bytes()).ok());
        }
        "scoped_identifier" | "macro_invocation" | "range_pattern" | "const_block"
        | "attribute_item" => {}
        "parameter" | "let_condition" => {
            if let Some(pattern) = node.child_by_field_name("pattern") {
                pattern_names(pattern, content, names);
            }
        }
        "field_pattern" => {
            if let Some(pattern) = node
                .child_by_field_name("pattern")
                .or_else(|| node.child_by_field_name("name"))
            {
                pattern_names(pattern, content, names);
            }
        }
        // An expression of a `let` chain binds nothing.
        "let_chain" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "let_condition" {
                    pattern_names(child, content, names);
                }
            }
        }
        "binary_expression" | "call_expression" | "unary_expression" => {}
        _ => {
            // Not the path of `Some(..)` or `Point { .. }`, nor a match guard.
            let skipped = node
                .child_by_field_name("type")
                .or_else(|| node.child_by_field_name("condition"));
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if Some(child) != skipped {
                    pattern_names(child, content, names);
                }
            }
        }
    }
}

/// `a::Type::<T>::name` as `a.Type.name`: type arguments of a path segment do
/// not change what is called.
fn dotted_path(node: Node, content: &str) -> String {
    let field = |name| {
        node.child_by_field_name(name)
            .map(|child| dotted_path(child, content))
    };
    let parts = match node.kind() {
        "generic_type" => field("type"),
        "scoped_identifier" => {
            field("name").map(|name| format!("{}.{name}", field("path").unwrap_or_default()))
        }
        _ => None,
    };
    parts.unwrap_or_else(|| {
        let text = node.utf8_text(content.as_bytes()).unwrap_or("");
        text.replace("::", ".")
    })
}

/// The type of `self` in `self.name(..)`. `callee` is below the call, and
/// `above` holds the nodes above the call: what lies between them is no
/// function, so it says nothing about `self`.
fn self_receiver_type(callee: Node, above: &[Node], content: &str) -> Option<String> {
    if callee.child_by_field_name("value")?.kind() != "self" {
        return None;
    }
    enclosing_self_type(above, content)
}

/// The type of `Self` in `Self::name(..)`. A longer path such as
/// `Self::Assoc::name` has none.
fn self_path_type(callee: Node, above: &[Node], content: &str) -> Option<String> {
    let path = callee.child_by_field_name("path")?;
    if path.utf8_text(content.as_bytes()).ok()? != "Self" {
        return None;
    }
    enclosing_self_type(above, content)
}

/// The type or trait of the method that holds the nodes `above`, qualified as
/// its symbol is. A closure belongs to the method around it; a nested `fn` has
/// none.
fn enclosing_self_type(above: &[Node], content: &str) -> Option<String> {
    let at = above.iter().rposition(|n| n.kind() == "function_item")?;
    let (outer, function) = (&above[..at], above[at]);
    let name = function.child_by_field_name("name")?;
    let name = name.utf8_text(content.as_bytes()).ok()?;
    let qualified = qualify_impl_method(function, outer, name, content)
        .or_else(|| qualify_trait_method(function, outer, name, content))?;
    qualified.rsplit_once('.').map(|(t, _)| t.to_string())
}

fn extract_method_call_name(node: Node, content: &str) -> String {
    let mut cursor = node.walk();
    let mut last_ident = String::new();
    for child in node.children(&mut cursor) {
        if child.kind() == "identifier" || child.kind() == "field_identifier" {
            last_ident = child
                .utf8_text(content.as_bytes())
                .unwrap_or("")
                .to_string();
        }
    }
    last_ident
}

fn find_enclosing_function(above: &[Node], content: &str) -> String {
    for parent in above.iter().rev() {
        if parent.kind() == "function_item" || parent.kind() == "impl_item" {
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
    use crate::index::call_graph::CallKind;
    use std::path::Path;

    /// The kinds of the calls of `load` in `content`, in order.
    fn load_calls(content: &str) -> Vec<CallKind> {
        extract_calls(Path::new("test.rs"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.callee_name == "load")
            .map(|e| e.call_kind)
            .collect()
    }

    #[test]
    fn a_call_of_a_parameter_or_local_is_a_call_of_a_value() {
        for content in [
            "fn run(load: impl Fn()) { load() }",
            "fn run((a, load): (u8, F)) { load() }",
            "fn run() { let f = |load: F| load(); }",
            "fn run() { let f = |load| { load() }; }",
            "fn run() { let load = make(); load(); }",
            "fn run() { let (mut load, _) = make(); if x { load() } }",
            "fn run(load: F) { let f = || load(); }",
            "fn run() { if let Some(load) = find() { load(); } }",
            "fn run() { match find() { Some(load) if load() => {} _ => {} } }",
            "fn run() { for load in all() { load(); } }",
            "fn run() { while let Ok(Job { load }) = next() { load(); } }",
        ] {
            assert_eq!(load_calls(content), [CallKind::Dynamic], "{content}");
        }
    }

    #[test]
    fn a_call_that_no_local_reaches_stays_a_plain_call() {
        for content in [
            "fn run() { load(); let load = 1; }",
            "fn run() { let load = load(); }",
            "fn run() { { let load = 1; } load(); }",
            "fn run(load: F) { fn inner() { load(); } }",
            "fn run(load: F) { fn load() {} load(); }",
            "fn run() { if let Some(load) = load() {} }",
            "fn run() { if let Some(load) = find() {} else { load(); } }",
            "fn run() { for load in load() {} }",
            "fn run(x: load) { load(); }",
            "fn run() { if x.load { load(); } }",
        ] {
            assert_eq!(load_calls(content), [CallKind::Direct], "{content}");
        }
    }

    /// The rows of `load` in `content`: its calls, then where it is handed over.
    fn load_rows(content: &str) -> Vec<&'static str> {
        extract_calls(Path::new("test.rs"), content, &[])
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
        for (content, expected) in [
            ("fn run(load: F) { load(); g(load); }", LOCAL),
            ("fn run(mut load: F) { load(); g(load); }", LOCAL),
            ("fn run(&self, x: load) { load(); g(load); }", FREE),
            ("fn run() { let load; load(); g(load); }", LOCAL),
            ("fn run() { load(); g(load); let load = 1; }", FREE),
            ("fn run() { let x = load; let load = 1; }", &["value"]),
            ("fn run() { let load = load; }", &["value"]),
            (
                "fn run() { let Some(load) = find() else { return; }; load(); g(load); }",
                LOCAL,
            ),
            (
                "fn run() { let Some(load) = find() else { load(); g(load); return; }; }",
                FREE,
            ),
            ("fn run() { let ref load = m(); load(); g(load); }", LOCAL),
            (
                "fn run() { let x @ Some(load) = m(); load(); g(load); }",
                LOCAL,
            ),
            (
                "fn run() { let &[load, ..] = m(); load(); g(load); }",
                LOCAL,
            ),
            (
                "fn run() { let Job { load } = m(); load(); g(load); }",
                LOCAL,
            ),
            (
                "fn run() { let Job { a: load } = m(); load(); g(load); }",
                LOCAL,
            ),
            (
                "fn run() { let Job { load: b } = m(); load(); g(load); }",
                FREE,
            ),
            ("fn run() { let load(x) = m(); load(); g(load); }", FREE),
            ("fn run() { let m!(load) = x; load(); g(load); }", FREE),
            ("fn run() { { let load = 1; } load(); g(load); }", FREE),
            ("fn run() { let load = 1; { load(); g(load); } }", LOCAL),
            ("fn run(load: F) { fn load() {} load(); g(load); }", FREE),
            (
                "fn run() { let load = 1; fn load() {} load(); g(load); }",
                LOCAL,
            ),
            (
                "fn run(load: F) { { load(); g(load); } fn load() {} }",
                FREE,
            ),
            ("fn run(load: F) { fn inner() { load(); g(load); } }", FREE),
            (
                "fn run() { let load = 1; fn inner() { load(); g(load); } }",
                FREE,
            ),
            (
                "fn run(load: F) { let f = || { load(); g(load); }; }",
                LOCAL,
            ),
            (
                "fn run() { let f = |(a, load): T| { load(); g(load); }; }",
                LOCAL,
            ),
            ("fn run() { for load in all() { load(); g(load); } }", LOCAL),
            ("fn run() { for load in load() {} }", &["plain"]),
            (
                "fn run() { match x { Some(load) => { load(); g(load); } None => {} } }",
                LOCAL,
            ),
            (
                "fn run() { match x { Some(load) => {} None => { load(); g(load); } } }",
                FREE,
            ),
            (
                "fn run() { match x { Some(load) if load() => {} _ => {} } }",
                LOCAL,
            ),
            (
                "fn run() { match x { y if load => { load(); g(load); } } }",
                FREE,
            ),
            ("fn run() { match x { load..=9 => load() } }", &["plain"]),
            ("fn run() { match load() { load => {} } }", &["plain"]),
            (
                "fn run() { if let Ok(load) | Err(load) = f() { load(); g(load); } }",
                LOCAL,
            ),
            (
                "fn run() { if let Some(load) = f() {} else { load(); g(load); } }",
                FREE,
            ),
            ("fn run() { if let Some(load) = load() {} }", &["plain"]),
            ("fn run() { if check(x) { load(); g(load); } }", FREE),
            (
                "fn run() { while let Some(load) = next() { load(); g(load); } }",
                LOCAL,
            ),
            ("fn run() { while let Some(load) = load() {} }", &["plain"]),
            (
                "fn run() { if let Some(load) = find() && load() {} }",
                LOCAL,
            ),
            (
                "fn run() { if load() && let Some(load) = find() {} }",
                &["plain"],
            ),
            (
                "fn run() { if ready() && let Some(load) = f() { load(); g(load); } }",
                LOCAL,
            ),
            ("fn run(load: F) { assert_eq!(load(), g(load)); }", LOCAL),
            ("fn run() { assert_eq!(load(), g(load)); }", FREE),
            ("fn run() { json!({ \"a\": load() }); }", &[]),
            (
                "fn run() { 'load: loop { load(); g(load); break 'load; } }",
                FREE,
            ),
        ] {
            assert_eq!(load_rows(content), expected, "{content}");
        }
    }

    #[test]
    fn a_long_flat_function_is_read() {
        let body: String = (0..3_000)
            .map(|i| format!("    let v{i} = make();\n    g(v{i}, w{i});\n"))
            .collect();
        let content = format!("fn run() {{\n{body}}}\n");
        let edges = extract_calls(Path::new("test.rs"), &content, &[]).unwrap();
        // Two calls and the one unbound name of each pair.
        assert_eq!(edges.len(), 9_000);
    }

    /// What `content` hands over by name, in the order of the text.
    fn values(content: &str) -> Vec<String> {
        extract_calls(Path::new("test.rs"), content, &[])
            .unwrap()
            .into_iter()
            .filter_map(|e| e.evidence.strip_prefix("value:").map(str::to_string))
            .collect()
    }

    /// 0797: every place where a function can be handed over by name.
    #[test]
    fn a_name_that_stands_as_a_value_is_read() {
        for (content, expected) in [
            ("fn run() { x.map_err(f); }", &["f"][..]),
            ("fn run() { S { a: f, b }; }", &["f", "b"]),
            ("fn run() { g((f, h), [k; N]); }", &["f", "h", "k"]),
            (
                "fn run() { let a = f; const B: F = h; static C: F = k; x.y = m; }",
                &["f", "h", "k", "m"],
            ),
            ("fn run() -> F { if x { return f; } g }", &["f", "g"]),
            (
                "fn run() { a(&f); b((h)); c(k as fn()); d(m::<u8>); }",
                &["f", "h", "k", "m"],
            ),
            ("fn run() { let x = f == g; }", &["f", "g"]),
            (
                "fn run() { let v = match n() { 0 => f, _ => { h } }; }",
                &["f", "h"],
            ),
            ("fn run() { let c = || f; }", &["f"]),
            (
                "fn run() { assert_eq!(f, g); vec![h]; println!(\"{}\", k); }",
                &["f", "g", "h", "k"],
            ),
            (
                "fn run() { a(module::f, Type::<u8>::g, Self::h); }",
                &["module::f", "Type::<u8>::g", "Self::h"],
            ),
            // Before the `let` the name is still the function.
            ("fn run() { g(f); let f = 1; }", &["f"]),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    /// 0798: outside a function a value is read by the same rules.
    #[test]
    fn a_value_outside_any_function_is_read() {
        for (content, expected) in [
            ("static IO: M = M { x: Some(sync) };", &["sync"][..]),
            ("const T: &[F] = &[f, g];", &["f", "g"]),
            ("impl A { const F: F = Self::f; }", &["Self::f"]),
            ("mod tests { static F: F = f; }", &["f"]),
            ("use a::f;\n#[attr(g)]\nstruct S { x: h }", &[]),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    #[test]
    fn a_name_that_is_no_value_of_a_function_is_not_read() {
        for content in [
            "fn run(f: F) { g(f); }",
            "fn run() { let f = make(); g(f); }",
            "fn run() { g(|f| h(f)); }",
            "fn run() { for f in all() { g(f); } }",
            "fn run() { if let Some(f) = find() { g(f); } }",
            "fn run() { match find() { Some(f) => g(f), None => {} } }",
            "fn run() { x.f; y.f(); S::new(); f(); }",
            "fn run() { json!(f); other! { f } }",
            "fn run() { use a::f; let v: Vec<f>; }",
            "#[attr(f)]\nfn run() {}",
            "fn run() { if f {} while f {} for x in f {} }",
        ] {
            assert_eq!(values(content), Vec::<String>::new(), "{content}");
        }
    }

    #[test]
    fn scoped_identifier_stores_dotted_qn_form() {
        // Foo::new() → callee Foo.new (not bare "new") for QN resolution.
        let content = r#"
fn caller() {
    let _ = Foo::new();
}
"#;
        let edges = extract_calls(Path::new("test.rs"), content, &[]).unwrap();
        let scoped: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "Foo.new")
            .collect();
        assert!(
            !scoped.is_empty(),
            "expected Foo.new callee, got: {:?}",
            edges.iter().map(|e| &e.callee_name).collect::<Vec<_>>()
        );
        assert!(
            edges.iter().all(|e| e.callee_name != "new"),
            "must not store bare new for scoped_identifier"
        );
        assert!(
            scoped[0].evidence.contains("Foo::new"),
            "evidence keeps original path text"
        );
        assert_eq!(scoped[0].call_kind, CallKind::Direct);
    }

    /// 0740: type arguments leave name and kind as they are, and `Self::name`
    /// carries its type.
    #[test]
    fn type_arguments_and_self_paths_are_read_as_ordinary_calls() {
        let content = r#"
impl<T> Holder<T> {
    fn run(&self) {
        self.size::<u8>();
        row.get::<u8>(0);
        size_of::<T>();
        serde_json::from_str::<T>(text);
        Self::make();
        Self::scale::<u8>();
        Self::Assoc::make();
        <Self as Named>::label();
        Matrix::<f64>::zeros();
        a::Grid::<
            Vec<u8>,
        >::fill::<u8>();
        fn inner() {
            Self::make();
        }
    }
}
"#;
        let edges = extract_calls(Path::new("test.rs"), content, &[]).unwrap();
        let seen: Vec<(&str, CallKind, Option<&str>)> = edges
            .iter()
            .filter(|e| !e.evidence.starts_with("value:"))
            .map(|e| {
                (
                    e.callee_name.as_str(),
                    e.call_kind.clone(),
                    e.self_type.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            vec![
                ("size", CallKind::MethodCall, Some("Holder")),
                ("get", CallKind::MethodCall, None),
                ("size_of", CallKind::Direct, None),
                ("serde_json.from_str", CallKind::Direct, None),
                ("Self.make", CallKind::Direct, Some("Holder")),
                ("Self.scale", CallKind::Direct, Some("Holder")),
                ("Self.Assoc.make", CallKind::Direct, None),
                ("<Self as Named>.label", CallKind::Direct, None),
                ("Matrix.zeros", CallKind::Direct, None),
                ("a.Grid.fill", CallKind::Direct, None),
                ("Self.make", CallKind::Direct, None),
            ]
        );
    }

    #[test]
    fn arguments_are_counted_without_comments_and_trailing_commas() {
        let content = r#"
fn run() {
    x.zero();
    x.one(|a, b| a + b);
    one(
        vec![1, 2], // first, only
    );
    T::two(x, (1, 2));
    x.three::<u8, u16>(a, /* b, */ c, f(d, e));
    x.unsure(a, #[cfg(unix)] b);
}
"#;
        let edges = extract_calls(Path::new("test.rs"), content, &[]).unwrap();
        let counts: Vec<(&str, Option<usize>)> = edges
            .iter()
            .filter(|e| !e.evidence.starts_with("value:"))
            .map(|e| (e.callee_name.as_str(), e.args))
            .collect();
        assert_eq!(
            counts,
            vec![
                ("zero", Some(0)),
                ("one", Some(1)),
                ("one", Some(1)),
                ("T.two", Some(2)),
                ("three", Some(3)),
                ("f", Some(2)),
                ("unsure", None),
            ]
        );
    }

    /// R1-07: extract Foo::new + resolve against Foo.new / Bar.new → Foo only.
    #[test]
    fn e2e_extract_foo_new_resolves_to_foo_only() {
        use crate::index::call_graph::ResolutionStatus;
        use crate::index::resolve::{
            ResolveCandidate, ResolveInput, build_resolve_maps, resolve_callee,
        };

        let content = r#"
fn caller() {
    let _ = Foo::new();
}
"#;
        let edges = extract_calls(Path::new("test.rs"), content, &[]).unwrap();
        let callee = edges
            .iter()
            .find(|e| e.callee_name == "Foo.new")
            .expect("Foo.new edge from extract");

        let (by_bare, by_qn) = build_resolve_maps(vec![
            ResolveCandidate {
                symbol_id: 1,
                file_id: 10,
                symbol_name: "new".to_string(),
                qualified_name: "Foo.new".to_string(),
                symbol_kind: "Method".to_string(),
            },
            ResolveCandidate {
                symbol_id: 2,
                file_id: 20,
                symbol_name: "new".to_string(),
                qualified_name: "Bar.new".to_string(),
                symbol_kind: "Method".to_string(),
            },
        ]);
        let bindings = std::collections::HashMap::new();
        let modules = std::collections::HashMap::new();
        let r = resolve_callee(ResolveInput {
            callee_name: &callee.callee_name,
            caller_file_id: 99,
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
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
        assert_ne!(r.callee_symbol_id, Some(2));
    }
}
