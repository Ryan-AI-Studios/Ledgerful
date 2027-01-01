use crate::index::call_facts::{loaded, unwrapped};
use crate::index::call_graph::{
    CallEdge, CallKind, EXPRESSION_EVIDENCE, ITSELF_EVIDENCE, LOADED_CALL, NEW_EVIDENCE,
    OWN_EVIDENCE, ResolutionStatus, VALUE_EVIDENCE,
};
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::Parser;

use super::common::{
    ScriptMethods, extract_ts_member_qualified, function_value, hosted_function, is_function,
    is_wrapper, script_methods,
};
use super::this_calls::{Classes, is_bound, private_callee};
use crate::index::module_exports::module_function;

pub fn extract_calls(path: &Path, content: &str, _symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    if is_minified(path, content) {
        return Ok(Vec::new());
    }
    let mut parser = Parser::new();
    parser
        .set_language(&super::select_ts_language(Some(path)))
        .into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let mut edges = Vec::new();
    let mut scopes = Scopes::new(content);
    let root = tree.root_node();
    (scopes.modules, scopes.taken) = modules_anywhere(root, content);
    scopes.written = script_methods(root, content);
    scopes.classes = Classes::read(root, content, &scopes.written);
    scopes.itself = module_function(root, content).map(|function| {
        let name = function.child_by_field_name("name");
        let name = name.and_then(|name| name.utf8_text(content.as_bytes()).ok());
        (function.id(), name)
    });
    let above = &mut Vec::new();
    collect_ts_call_edges(root, above, content, &mut scopes, &mut edges, path);
    // After all calls: a call is enough where a function also names its target.
    collect_ts_value_edges(root, above, content, &mut scopes, &mut edges, path);
    // What the file only gives out is no use of it (0798).
    let given = super::given_out::name_starts(root, content);
    edges.retain(|edge| {
        !edge.evidence.starts_with(VALUE_EVIDENCE) || edge.at.is_none_or(|at| !given.contains(&at))
    });
    Ok(edges)
}

/// The classes of a script, for a method that is called on an object of one
/// (0845).
pub(crate) struct ScriptClasses<'c>(Classes<'c>);

impl<'c> ScriptClasses<'c> {
    /// `None` when the file cannot be parsed.
    pub(crate) fn read(path: &str, content: &'c str) -> Option<Self> {
        let mut parser = Parser::new();
        parser
            .set_language(&super::select_ts_language(Some(Path::new(path))))
            .ok()?;
        let tree = crate::index::syntax_tree::parse(&mut parser, content).ok()?;
        let root = tree.root_node();
        let written = script_methods(root, content);
        Some(Self(Classes::read(root, content, &written)))
    }

    /// See [`Classes::above`].
    pub(crate) fn above(&self, at: usize) -> Vec<usize> {
        self.0.above(at)
    }

    /// See [`Classes::mark_of`].
    pub(crate) fn mark_of(&self, at: usize, name: &str) -> Option<String> {
        self.0.mark_of(at, name)
    }

    /// See [`Classes::static_only`].
    pub(crate) fn static_only(&self, at: usize, name: &str) -> bool {
        self.0.static_only(at, name)
    }
}

/// Whether the name says that a tool shortened the names in the script.
pub(crate) fn has_minified_name(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    [".min.js", ".min.mjs", ".min.cjs"]
        .iter()
        .any(|end| path.ends_with(end))
}

/// Whether a script was written by a tool that shortens names, so that its calls,
/// routes and patterns say nothing: `.min.js`, or a `.js`, `.mjs` or `.cjs` file of
/// more than 10,000 bytes with more than 110 bytes to a line. What stands in
/// strings does not count: an image in a string shortens no name (0792).
pub(crate) fn is_minified(path: &Path, content: &str) -> bool {
    /// Parsing a larger script only to find its strings takes too long.
    const MAX_PARSED: usize = 1_000_000;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let name = name.to_ascii_lowercase();
    if has_minified_name(&name) {
        return true;
    }
    let is_script = [".js", ".mjs", ".cjs"]
        .iter()
        .any(|end| name.ends_with(end));
    if !is_script || content.len() <= 10_000 {
        return false;
    }
    let has_long_lines = |bytes: usize, lines: usize| bytes / lines.max(1) > 110;
    let bytes = bytes_without_cr(content);
    let lines = content.lines().count();
    if !has_long_lines(bytes, lines) || content.len() > MAX_PARSED {
        return has_long_lines(bytes, lines);
    }
    let strings = string_parts(path, content);
    let in_strings: usize = strings.iter().map(|part| bytes_without_cr(part)).sum();
    // Only whole lines: one with a `${..}` or an end of the string has code too.
    let lines_in_strings: usize = strings
        .iter()
        .map(|part| part.matches('\n').count().saturating_sub(1))
        .sum();
    has_long_lines(
        bytes.saturating_sub(in_strings),
        lines.saturating_sub(lines_in_strings),
    )
}

fn bytes_without_cr(text: &str) -> usize {
    text.len() - text.matches('\r').count()
}

/// The strings of a script, those in backticks in parts around each `${..}`.
/// No byte is in two parts.
fn string_parts<'a>(path: &Path, content: &'a str) -> Vec<&'a str> {
    let mut parser = Parser::new();
    let language = super::select_ts_language(Some(path));
    if parser.set_language(&language).is_err() {
        return Vec::new();
    }
    let Ok(tree) = crate::index::syntax_tree::parse(&mut parser, content) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    let mut cursor = tree.walk();
    // Without recursion: a shortened script can nest deeper than the stack.
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "string" => parts.push(&content[node.byte_range()]),
            "template_string" => {
                let mut start = node.start_byte();
                for child in node.children(&mut cursor) {
                    if child.kind() == "template_substitution" {
                        parts.push(&content[start..child.start_byte()]);
                        start = child.end_byte();
                        nodes.push(child);
                    }
                }
                parts.push(&content[start..node.end_byte()]);
            }
            _ => nodes.extend(node.children(&mut cursor)),
        }
    }
    parts
}

/// `above` holds the nodes above `node`, the root first; see
/// [`crate::index::syntax_tree::Surroundings`] for why the walk carries them.
fn collect_ts_call_edges<'t>(
    node: tree_sitter::Node<'t>,
    above: &mut Vec<tree_sitter::Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
    path: &Path,
) {
    let kind = node.kind();

    if kind == "call_expression" {
        let caller_name = find_ts_enclosing_function(node, above, content, scopes);
        let callee_node = node.child(0);
        if let Some(callee) = callee_node {
            match callee.kind() {
                "identifier" => {
                    let name = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() {
                        let (mark, callee) = itself_mark(node, above, &name, scopes);
                        let evidence = format!("call_expr:{name}(){mark}");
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
                            callee_name: callee,
                            callee_file: None,
                            resolution_status,
                            confidence: call_kind.default_confidence(),
                            call_kind,
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
                "member_expression" => {
                    // e.g. obj.method() / axios.get() — store dotted receiver.field
                    // so external members do not false-resolve to bare local names.
                    let mut callee_name = private_callee(callee, content)
                        .unwrap_or_else(|| extract_ts_member_qualified(callee, content));
                    // `this.name()` and `super.name()` of a known method (0816).
                    let this_mark = scopes.marked(callee, node, above);
                    if let Some((written, _)) = &this_mark {
                        callee_name.clone_from(written);
                    }
                    if !callee_name.is_empty() {
                        let full_text =
                            node.utf8_text(content.as_bytes()).unwrap_or("").to_string();
                        let mut evidence = format!("method_call:{full_text}");
                        if let Some(class) = new_receiver(callee, content)
                            && !callee_name.contains('.')
                        {
                            evidence.push_str(NEW_EVIDENCE);
                            evidence.push_str(class);
                        }
                        if let Some((_, mark)) = this_mark {
                            evidence.push_str(&mark);
                        } else if !callee_name.contains('.')
                            && new_receiver(callee, content).is_none()
                            && on_expression(callee, content)
                        {
                            evidence.push_str(EXPRESSION_EVIDENCE);
                        }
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
                    // Variable/lambda call or other dynamic pattern
                    let text = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !text.is_empty() {
                        // `require('./a')(..)` calls the module (0814).
                        let (call_kind, resolution_status, evidence) =
                            match required_module(callee, content) {
                                Some(module) => (
                                    CallKind::Direct,
                                    ResolutionStatus::Resolved,
                                    format!("{LOADED_CALL}{module}"),
                                ),
                                None => (
                                    CallKind::Dynamic,
                                    ResolutionStatus::Unresolved,
                                    format!("dynamic:{text}"),
                                ),
                            };
                        // `super(..)` calls the constructor above (0822).
                        let mut evidence = evidence;
                        if callee.kind() == "super"
                            && let Some(mark) = scopes.super_constructed(node, above)
                        {
                            evidence.push_str(&mark);
                        }
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name: text,
                            callee_file: None,
                            confidence: call_kind.default_confidence(),
                            call_kind,
                            resolution_status,
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
            }
        }
    } else if kind == "new_expression" {
        let caller_name = find_ts_enclosing_function(node, above, content, scopes);
        // new_expression has a "constructor" named field for the type identifier.
        let ctor_node = node.child_by_field_name("constructor");
        if let Some(ctor) = ctor_node {
            let name = ctor.utf8_text(content.as_bytes()).unwrap_or("").to_string();
            if !name.is_empty() {
                let (mark, callee) = itself_mark(node, above, &name, scopes);
                let mut evidence = format!("new_expr:new {name}(){mark}");
                // `new Name()` of a local class is none of the module (0801).
                let local = declared_local(above, &name, scopes);
                // `new Name()` of a class of the file (0822).
                if mark.is_empty()
                    && !local
                    && ctor.kind() == "identifier"
                    && let Some(init) = scopes.classes.constructed(&name, above)
                {
                    evidence.push_str(&init);
                }
                let (call_kind, resolution_status) = if local {
                    (CallKind::Dynamic, ResolutionStatus::Unresolved)
                } else {
                    (CallKind::MethodCall, ResolutionStatus::Resolved)
                };
                edges.push(CallEdge {
                    caller_name,
                    caller_file: path.to_path_buf(),
                    callee_name: callee,
                    callee_file: None,
                    resolution_status,
                    confidence: call_kind.default_confidence(),
                    call_kind,
                    evidence,
                    self_type: None,
                    args: None,
                    at: Some(node.start_byte()),
                });
            }
        }
    } else if matches!(kind, "jsx_opening_element" | "jsx_self_closing_element")
        && let Some(name_node) = node.child_by_field_name("name")
    {
        // `<Row />` calls the component `Row`; `<div>` is an HTML element.
        let component = match name_node.kind() {
            "identifier" => name_node
                .utf8_text(content.as_bytes())
                .ok()
                .filter(|name| !name.starts_with(|c: char| c.is_ascii_lowercase()))
                .map(|name| {
                    let kind = if bound_by_value(node, above, name, scopes) {
                        CallKind::Dynamic
                    } else {
                        CallKind::Direct
                    };
                    (name.to_string(), kind)
                }),
            "member_expression" => Some((
                extract_ts_member_qualified(name_node, content),
                CallKind::MethodCall,
            )),
            _ => None,
        };
        if let Some((name, call_kind)) = component.filter(|(name, _)| !name.is_empty()) {
            let (mark, callee) = itself_mark(node, above, &name, scopes);
            edges.push(CallEdge {
                caller_name: find_ts_enclosing_function(node, above, content, scopes),
                caller_file: path.to_path_buf(),
                evidence: format!("jsx:{name}{mark}"),
                callee_name: callee,
                callee_file: None,
                resolution_status: if call_kind == CallKind::Dynamic {
                    ResolutionStatus::Unresolved
                } else {
                    ResolutionStatus::Resolved
                },
                confidence: call_kind.default_confidence(),
                call_kind,
                self_type: None,
                args: None,
                at: Some(node.start_byte()),
            });
        }
    }

    // Recurse into children
    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ts_call_edges(child, above, content, scopes, edges, path);
    }
    above.pop();
}

/// The module of `require('./a')(..)` when it can be a file of the project.
fn required_module<'c>(callee: tree_sitter::Node, content: &'c str) -> Option<&'c str> {
    let call = unwrapped(callee);
    let function = call.child_by_field_name("function")?;
    if call.kind() != "call_expression" || function.utf8_text(content.as_bytes()) != Ok("require") {
        return None;
    }
    loaded(call, content).filter(|module| {
        ["./", "../", "@/", "~/", "#/"]
            .iter()
            .any(|start| module.starts_with(start))
            || matches!(*module, "." | "..")
    })
}

/// Whether the object of the member call `callee` is a call, a construction or a
/// literal, also in brackets, after `await`, with `!`, as `(kit = make())` or behind
/// `satisfies`: its name says nothing of it (0907). An `as` cast says a class of its
/// own, which is not followed, but `as any` and `as unknown` say none.
fn on_expression(callee: tree_sitter::Node, content: &str) -> bool {
    let mut object = callee.child_by_field_name("object");
    while let Some(node) = object {
        match node.kind() {
            "parenthesized_expression"
            | "await_expression"
            | "non_null_expression"
            | "satisfies_expression" => object = expression_in(node),
            "as_expression" | "type_assertion" => {
                object = cast_to_anything(node, content)
                    .then(|| expression_in(node))
                    .flatten();
            }
            "assignment_expression" => object = node.child_by_field_name("right"),
            kind => {
                return matches!(
                    kind,
                    "call_expression"
                        | "new_expression"
                        | "yield_expression"
                        | "string"
                        | "template_string"
                        | "number"
                        | "regex"
                        | "array"
                        | "object"
                        | "true"
                        | "false"
                        | "unary_expression"
                        | "arrow_function"
                        | "function_expression"
                );
            }
        }
    }
    false
}

/// The expression that `node`, a wrapper such as `(x)` or `x as T`, stands around.
fn expression_in(node: tree_sitter::Node) -> Option<tree_sitter::Node> {
    let mut cursor = node.walk();
    let mut parts = node
        .named_children(&mut cursor)
        .filter(|part| !part.is_extra());
    match node.kind() {
        // The type stands first in `<T>x`.
        "type_assertion" => parts.last(),
        _ => parts.next(),
    }
}

/// Whether the cast `node` is to `any` or `unknown`.
fn cast_to_anything(node: tree_sitter::Node, content: &str) -> bool {
    let mut cursor = node.walk();
    let parts: Vec<_> = node
        .named_children(&mut cursor)
        .filter(|part| !part.is_extra())
        .collect();
    let written = match node.kind() {
        "type_assertion" => parts.first(),
        _ => parts.last(),
    };
    written.is_some_and(|part| {
        part.utf8_text(content.as_bytes())
            .is_ok_and(|text| matches!(text.trim_matches(['<', '>', ' ']), "any" | "unknown"))
    })
}

/// `List` of the callee `new List(..).push` (0818).
fn new_receiver<'c>(callee: tree_sitter::Node, content: &'c str) -> Option<&'c str> {
    let object = unwrapped(callee.child_by_field_name("object")?);
    if object.kind() != "new_expression" {
        return None;
    }
    let class = object.child_by_field_name("constructor")?;
    if class.kind() != "identifier" {
        return None;
    }
    class.utf8_text(content.as_bytes()).ok()
}

/// The mark of a call of the own name of a function around it, and the callee:
/// [`ITSELF_EVIDENCE`] for the module function (0814), [`OWN_EVIDENCE`] with the
/// name of its row for another one (0815). Else no mark, and `name`.
fn itself_mark(
    node: tree_sitter::Node,
    above: &[tree_sitter::Node],
    name: &str,
    scopes: &mut Scopes,
) -> (&'static str, String) {
    let none = ("", name.to_string());
    let module = matches!(scopes.itself, Some((_, Some(own))) if own == name);
    let named = scopes.written.own.contains(name);
    if !(module || named) || bound_by_value(node, above, name, scopes) {
        return none;
    }
    for &around in above.iter().rev() {
        if scopes
            .itself
            .is_some_and(|(id, own)| id == around.id() && own == Some(name))
        {
            return (ITSELF_EVIDENCE, name.to_string());
        }
        if let Some((own, row)) = scopes.written.own_names.get(&around.id())
            && *own == name
            && scopes.itself.is_none_or(|(id, _)| id != around.id())
        {
            return (OWN_EVIDENCE, row.clone());
        }
        // A function of the name inside it is another one.
        if around.kind() == "statement_block" && scopes.bound(around, name).symbol {
            break;
        }
    }
    none
}

/// The names that stand as a value, such as `toEntry` of `list.map(toEntry)`
/// (0797), also outside any function (0798). Which of them are functions is for the resolver.
fn collect_ts_value_edges<'t>(
    node: tree_sitter::Node<'t>,
    above: &mut Vec<tree_sitter::Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
    path: &Path,
) {
    // `ns.run` of an imported `ns` (0803); whether `ns` is the module where it
    // stands is for the resolver.
    let mut kind = CallKind::Direct;
    let name = match node.kind() {
        "identifier" | "shorthand_property_identifier" if is_value_position(node, above) => {
            node.utf8_text(content.as_bytes()).ok().filter(|name| {
                if !bound_by_value(node, above, name, scopes) {
                    return true;
                }
                // A local can be what a `require` gives (0817).
                kind = CallKind::Dynamic;
                scopes.taken.contains(name)
            })
        }
        "member_expression" if is_value_position(node, above) => node
            .utf8_text(content.as_bytes())
            .ok()
            .filter(|path| is_path_of(path, &scopes.modules)),
        _ => None,
    };
    if let Some(name) = name {
        let (mark, callee) = itself_mark(node, above, name, scopes);
        let resolution_status = if kind == CallKind::Dynamic {
            ResolutionStatus::Unresolved
        } else {
            ResolutionStatus::Resolved
        };
        edges.push(CallEdge {
            caller_name: find_ts_enclosing_function(node, above, content, scopes),
            caller_file: path.to_path_buf(),
            callee_name: callee,
            callee_file: None,
            resolution_status,
            confidence: kind.default_confidence(),
            call_kind: kind,
            evidence: format!("{VALUE_EVIDENCE}{name}{mark}"),
            self_type: None,
            args: None,
            at: Some(node.start_byte()),
        });
    }

    // `on(this.name)` and `this.name.bind(this)` use the method (0816).
    if node.kind() == "member_expression"
        && (is_value_position(node, above) || is_bound(node, above, content))
        && let Some((callee, mark)) = scopes.marked(node, node, above)
    {
        edges.push(CallEdge {
            caller_name: find_ts_enclosing_function(node, above, content, scopes),
            caller_file: path.to_path_buf(),
            evidence: format!("{VALUE_EVIDENCE}{callee}{mark}"),
            callee_name: callee,
            callee_file: None,
            call_kind: CallKind::Direct,
            resolution_status: ResolutionStatus::Resolved,
            confidence: CallKind::Direct.default_confidence(),
            self_type: None,
            args: None,
            at: Some(node.start_byte()),
        });
    }

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ts_value_edges(child, above, content, scopes, edges, path);
    }
    above.pop();
}

/// The names that hold a module somewhere in the file: `import * as ns`,
/// `import ns = require(..)` and `const ns = require(..)`. And the names that a
/// declaration takes from a `require` (0817), also `a` of `const { a } = ..`.
fn modules_anywhere<'c>(
    root: tree_sitter::Node,
    content: &'c str,
) -> (HashSet<&'c str>, HashSet<&'c str>) {
    let mut names = HashSet::new();
    let mut taken = Vec::new();
    let mut nodes = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = nodes.pop() {
        let name = match node.kind() {
            "namespace_import" | "import_require_clause" => node
                .named_children(&mut cursor)
                .find(|child| child.kind() == "identifier"),
            "variable_declarator" => node
                .child_by_field_name("value")
                .and_then(|value| loaded(value, content))
                .and_then(|_| node.child_by_field_name("name")),
            _ => None,
        };
        names.extend(name.and_then(|name| name.utf8_text(content.as_bytes()).ok()));
        if node.kind() == "variable_declarator"
            && let Some(value) = node.child_by_field_name("value")
            && let Some(name) = node.child_by_field_name("name")
            && takes_module(value, content)
        {
            pattern_names(name, content, &mut taken);
        }
        nodes.extend(node.named_children(&mut cursor));
    }
    (names, taken.into_iter().collect())
}

/// Whether `value` is `require('./a')`, `require('./a').b` or `..['b']`.
fn takes_module(value: tree_sitter::Node, content: &str) -> bool {
    let value = unwrapped(value);
    let holder = match value.kind() {
        "member_expression" | "subscript_expression" => value.child_by_field_name("object"),
        _ => None,
    };
    loaded(holder.unwrap_or(value), content).is_some()
}

/// Whether `path` is one of `modules` and a name after a dot.
fn is_path_of(path: &str, modules: &HashSet<&str>) -> bool {
    path.split_once('.').is_some_and(|(first, rest)| {
        modules.contains(first)
            && rest
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
    })
}

/// Whether the expression `node` is handed on: an argument, a property, an
/// item, what is assigned or returned, an operand, a decorator. A place that is
/// not listed, such as a type, a pattern or an export, is not one.
fn is_value_position<'t>(mut node: tree_sitter::Node<'t>, above: &[tree_sitter::Node<'t>]) -> bool {
    for (at, &parent) in above.iter().enumerate().rev() {
        let is = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            // `(f)`, `f as T` and `f!` stand where the whole stands.
            "parenthesized_expression"
            | "non_null_expression"
            | "type_assertion"
            | "await_expression" => {}
            "as_expression" | "satisfies_expression" if parent.named_child(0) == Some(node) => {}
            // An object holds a bare name only as `{ name }`.
            "arguments" | "array" | "object" | "return_statement" | "yield_expression"
            // `@sealed`; `@sealed()` is a call.
            | "decorator" => {
                return true;
            }
            "pair"
            | "variable_declarator"
            | "public_field_definition"
            | "field_definition"
            | "required_parameter"
            | "optional_parameter" => return is("value"),
            "assignment_expression"
            | "augmented_assignment_expression"
            | "assignment_pattern"
            | "object_assignment_pattern" => return is("right"),
            "binary_expression" => return is("left") || is("right"),
            "ternary_expression" => return is("consequence") || is("alternative"),
            "arrow_function" => return is("body"),
            "jsx_expression" => {
                return above[..at]
                    .last()
                    .is_some_and(|p| p.kind() == "jsx_attribute");
            }
            _ => return false,
        }
        node = parent;
    }
    false
}

/// What a scope says of one name.
#[derive(Debug, Default, Clone, Copy)]
struct Bound {
    /// A parameter or a local of the name.
    value: bool,
    /// A function of the name that the index has as a symbol.
    symbol: bool,
    /// A `class`, `enum` or `namespace` of the name, also the own name of a
    /// class expression.
    declared: bool,
}

/// What each scope of a file binds, read when first asked: reading a long block
/// or body again for every name is slow.
struct Scopes<'c> {
    content: &'c str,
    /// By the id of the scope node.
    read: HashMap<usize, HashMap<&'c str, Bound>>,
    /// See [`modules_anywhere`].
    modules: HashSet<&'c str>,
    /// Also of [`modules_anywhere`]: the names taken from a `require`.
    taken: HashSet<&'c str>,
    /// The id of the [`module_function`], with its own name.
    itself: Option<(usize, Option<&'c str>)>,
    /// See [`script_methods`].
    written: ScriptMethods<'c>,
    /// The classes of the file, for `this.name` (0816).
    classes: Classes<'c>,
}

impl<'c> Scopes<'c> {
    fn new(content: &'c str) -> Self {
        Self {
            content,
            read: HashMap::new(),
            modules: HashSet::new(),
            taken: HashSet::new(),
            itself: None,
            written: ScriptMethods::default(),
            classes: Classes::default(),
        }
    }

    /// See [`Classes::marked`].
    fn marked<'t>(
        &self,
        member: tree_sitter::Node<'t>,
        at: tree_sitter::Node<'t>,
        above: &[tree_sitter::Node<'t>],
    ) -> Option<(String, String)> {
        self.classes
            .marked(member, at, above, &self.written, self.content)
    }

    /// See [`Classes::super_constructed`].
    fn super_constructed<'t>(
        &self,
        call: tree_sitter::Node<'t>,
        above: &[tree_sitter::Node<'t>],
    ) -> Option<String> {
        self.classes.super_constructed(call, above, &self.written)
    }

    fn bound(&mut self, scope: tree_sitter::Node, name: &str) -> Bound {
        let content = self.content;
        // The own name of the module function, or of one with a row (0815), is
        // a function, no value.
        let itself = self.itself.is_some_and(|(id, _)| id == scope.id())
            || self.written.own_names.contains_key(&scope.id());
        self.read
            .entry(scope.id())
            .or_insert_with(|| read_scope(scope, content, itself))
            .get(name)
            .copied()
            .unwrap_or_default()
    }
}

/// The names that the scope `node` binds itself.
fn read_scope<'c>(
    node: tree_sitter::Node,
    content: &'c str,
    itself: bool,
) -> HashMap<&'c str, Bound> {
    let mut values = Vec::new();
    let mut symbols = Vec::new();
    let mut declared = Vec::new();
    let field = |name| node.child_by_field_name(name);
    match node.kind() {
        "statement_block" => {
            let mut cursor = node.walk();
            for statement in node.named_children(&mut cursor) {
                declaration_names(statement, content, &mut values);
                symbol_names(statement, content, &mut symbols);
                declared.extend(type_name(statement, content));
            }
        }
        "switch_body" => {
            let mut cursor = node.walk();
            for case in node.named_children(&mut cursor) {
                let mut cursor = case.walk();
                for statement in case.named_children(&mut cursor) {
                    declaration_names(statement, content, &mut values);
                    declared.extend(type_name(statement, content));
                }
            }
        }
        "for_statement" => {
            if let Some(initializer) = field("initializer") {
                declaration_names(initializer, content, &mut values);
            }
        }
        // `for (x of ..)` without `const` or `let` declares nothing.
        "for_in_statement" => {
            if field("kind").is_some()
                && let Some(left) = field("left")
            {
                pattern_names(left, content, &mut values);
            }
        }
        "catch_clause" => {
            if let Some(parameter) = field("parameter") {
                pattern_names(parameter, content, &mut values);
            }
        }
        // The name of a class expression holds only inside it.
        "class" => {
            declared.extend(field("name").and_then(|n| n.utf8_text(content.as_bytes()).ok()));
        }
        "function_declaration"
        | "function_expression"
        | "generator_function"
        | "generator_function_declaration"
        | "arrow_function"
        | "method_definition" => {
            // So does that of a function expression.
            if !itself && matches!(node.kind(), "function_expression" | "generator_function") {
                values.extend(field("name").and_then(|n| n.utf8_text(content.as_bytes()).ok()));
            }
            if let Some(parameter) = field("parameter") {
                pattern_names(parameter, content, &mut values);
            }
            if let Some(list) = field("parameters") {
                let mut cursor = list.walk();
                for p in list.named_children(&mut cursor) {
                    if let Some(x) = p
                        .child_by_field_name("pattern")
                        .or_else(|| p.child_by_field_name("name"))
                    {
                        pattern_names(x, content, &mut values);
                    }
                }
            }
            if let Some(body) = field("body") {
                let mut vars = Vec::new();
                var_names(body, content, &mut vars);
                // Only a body that says `var` can declare one.
                if !vars.is_empty()
                    && content
                        .get(body.byte_range())
                        .is_some_and(|text| text.contains("var"))
                {
                    values.append(&mut vars);
                }
            }
        }
        _ => {}
    }
    let mut read: HashMap<&'c str, Bound> = HashMap::new();
    for name in values {
        read.entry(name).or_default().value = true;
    }
    for name in symbols {
        read.entry(name).or_default().symbol = true;
    }
    for name in declared {
        let bound = read.entry(name).or_default();
        bound.value = true;
        bound.declared = true;
    }
    read
}

/// Whether `name` is a local `class`, `enum` or `namespace` there.
fn declared_local(above: &[tree_sitter::Node], name: &str, scopes: &mut Scopes) -> bool {
    above.iter().any(|&node| {
        matches!(node.kind(), "statement_block" | "switch_body" | "class")
            && scopes.bound(node, name).declared
    })
}

/// The name of the `class`, `enum` or `namespace` that `statement` declares.
fn type_name<'c>(mut statement: tree_sitter::Node, content: &'c str) -> Option<&'c str> {
    // A `namespace` is an expression to the grammar.
    if statement.kind() == "expression_statement" {
        statement = statement.named_child(0)?;
    }
    if !matches!(
        statement.kind(),
        "class_declaration" | "abstract_class_declaration" | "enum_declaration" | "internal_module"
    ) {
        return None;
    }
    let name = statement.child_by_field_name("name")?;
    // `namespace a.b` and `module "a"` bind no name of their own here.
    if matches!(name.kind(), "nested_identifier" | "string") {
        return None;
    }
    name.utf8_text(content.as_bytes()).ok()
}

/// Whether an enclosing function has a parameter or a local of this name. A
/// `const` of the module itself is not one, and neither is a local function
/// that the index has as a symbol.
fn bound_by_value(
    _call: tree_sitter::Node,
    above: &[tree_sitter::Node],
    name: &str,
    scopes: &mut Scopes,
) -> bool {
    let mut local = false;
    for &node in above.iter().rev() {
        match node.kind() {
            "statement_block" => {
                let found = scopes.bound(node, name);
                if !local && found.symbol {
                    return false;
                }
                local |= found.value;
            }
            "switch_body" | "for_statement" | "for_in_statement" | "catch_clause" | "class" => {
                local |= scopes.bound(node, name).value;
            }
            "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
            | "arrow_function"
            | "method_definition"
                if local || scopes.bound(node, name).value =>
            {
                return true;
            }
            _ => {}
        }
    }
    // A local of a block outside any function.
    local
}

/// Add the name of a statement that declares a function that the index has as a
/// symbol: `function name() {}` or `const name = () => ..`, also a generator or
/// a function expression.
fn symbol_names<'c>(statement: tree_sitter::Node, content: &'c str, names: &mut Vec<&'c str>) {
    let name_of = |n: tree_sitter::Node| {
        n.child_by_field_name("name")
            .and_then(|x| x.utf8_text(content.as_bytes()).ok())
    };
    match statement.kind() {
        "function_declaration" | "generator_function_declaration" => {
            names.extend(name_of(statement));
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = statement.walk();
            for declarator in statement.named_children(&mut cursor) {
                if declarator
                    .child_by_field_name("value")
                    .and_then(function_value)
                    .is_some()
                {
                    names.extend(name_of(declarator));
                }
            }
        }
        _ => {}
    }
}

/// Add the names that the statement `node` declares.
fn declaration_names<'c>(node: tree_sitter::Node, content: &'c str, names: &mut Vec<&'c str>) {
    let mut named = |n: tree_sitter::Node| {
        if let Some(x) = n.child_by_field_name("name") {
            pattern_names(x, content, names);
        }
    };
    match node.kind() {
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = node.walk();
            for declarator in node.named_children(&mut cursor) {
                named(declarator);
            }
        }
        "function_declaration" | "generator_function_declaration" => named(node),
        _ => {}
    }
}

/// A `var` belongs to its whole function, from any block of it.
fn var_names<'c>(node: tree_sitter::Node, content: &'c str, names: &mut Vec<&'c str>) {
    match node.kind() {
        "variable_declaration" => return declaration_names(node, content, names),
        // `for (var x of ..)` and `for (var x in ..)`.
        "for_in_statement" => {
            if node
                .child_by_field_name("kind")
                .is_some_and(|kind| kind.utf8_text(content.as_bytes()) == Ok("var"))
                && let Some(left) = node.child_by_field_name("left")
            {
                pattern_names(left, content, names);
            }
        }
        "function_declaration"
        | "function_expression"
        | "generator_function"
        | "generator_function_declaration"
        | "arrow_function"
        | "method_definition" => return,
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        var_names(child, content, names);
    }
}

pub(super) fn pattern_names<'c>(
    node: tree_sitter::Node,
    content: &'c str,
    names: &mut Vec<&'c str>,
) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            names.extend(node.utf8_text(content.as_bytes()).ok());
        }
        "pair_pattern" => {
            if let Some(value) = node.child_by_field_name("value") {
                pattern_names(value, content, names);
            }
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = node.child_by_field_name("left") {
                pattern_names(left, content, names);
            }
        }
        "object_pattern" | "array_pattern" | "rest_pattern" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                pattern_names(child, content, names);
            }
        }
        _ => {}
    }
}

/// Walk up to find the nearest enclosing function/arrow function and return its name.
fn find_ts_enclosing_function(
    _node: tree_sitter::Node,
    above: &[tree_sitter::Node],
    content: &str,
    scopes: &Scopes,
) -> String {
    for (at, parent) in above.iter().enumerate().rev() {
        // The module function can be `default` in the index, so the position
        // says which row it is (0814).
        if scopes.itself.is_some_and(|(id, _)| id == parent.id()) {
            return "<arrow>".to_string();
        }
        // A method that the file writes on one of its own names (0815).
        if let Some(method) = scopes.written.methods.get(&parent.id()) {
            return format!("{}.{}", method.owner, method.name);
        }
        match parent.kind() {
            // A function expression with a host goes by that, not by its own name
            // (0802): the variable, or as for an arrow function the position.
            "function_expression" | "generator_function" => {
                if let Some(host) = above[..at].iter().rposition(|n| !is_wrapper(n.kind()))
                    && let Some((function, name)) = hosted_function(above[host], content)
                    && function.id() == parent.id()
                {
                    match above[host].kind() {
                        "variable_declarator" => return name.to_string(),
                        // `exports.name` inside a function gives no symbol.
                        "assignment_expression"
                            if above[..host].iter().any(|n| is_function(n.kind())) => {}
                        _ => return "<arrow>".to_string(),
                    }
                }
                // A callback keeps its own name, else it is part of what is around.
                if let Some(name) = parent.child_by_field_name("name") {
                    return name.utf8_text(content.as_bytes()).unwrap_or("").to_string();
                }
            }
            "function_declaration" | "generator_function_declaration" | "method_definition" => {
                // Find the name identifier
                let mut cursor = parent.walk();
                for child in parent.children(&mut cursor) {
                    if matches!(
                        child.kind(),
                        "identifier" | "property_identifier" | "private_property_identifier"
                    ) {
                        return child
                            .utf8_text(content.as_bytes())
                            .unwrap_or("")
                            .to_string();
                    }
                }
            }
            "arrow_function" => {
                // Arrow functions may not have a name; try the variable binding.
                if let Some(var_parent) = above[..at].last()
                    && var_parent.kind() == "variable_declarator"
                {
                    let mut cursor = var_parent.walk();
                    for child in var_parent.children(&mut cursor) {
                        if child.kind() == "identifier" {
                            return child
                                .utf8_text(content.as_bytes())
                                .unwrap_or("")
                                .to_string();
                        }
                    }
                }
                return "<arrow>".to_string();
            }
            _ => {}
        }
    }
    "<module>".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::call_graph::CallKind;
    use std::path::Path;

    /// Whether the evidence of the call of `run` says that its object is an
    /// expression (0907).
    fn on_an_expression(content: &str) -> bool {
        let calls = extract_calls(Path::new("a.ts"), content, &[]).unwrap();
        let mut marked = calls
            .iter()
            .filter(|edge| edge.callee_name.ends_with("run"))
            .map(|edge| edge.evidence.ends_with(EXPRESSION_EVIDENCE));
        marked.next().expect("a call of `run`")
    }

    #[test]
    fn a_call_on_a_call_or_a_construction_of_a_script_is_marked() {
        for object in [
            "make()",
            "(make())",
            "(await make())",
            "make()!",
            "a.b().c()",
            "new ns.Kit()",
            "new this.ctor()",
            "'a'",
            "[1]",
            "(kit = make())",
            "(make() satisfies Kit)",
            "(make() as any)",
            "(<unknown>make())",
            "(-1)",
            "(typeof kit)",
            "(true)",
            "(() => 1)",
            "(function () {})",
        ] {
            let content = format!("async function f() {{ {object}.run(); }}");
            assert!(on_an_expression(&content), "{object}");
        }
        for object in [
            "kit",
            "this.kit",
            "kits[0]",
            "(make() as Kit)",
            "(<Kit>make())",
            "(kit as any)",
            "(other = kit)",
            // `new Kit()` of a plain name has its own mark (0818).
            "new Kit()",
            "(a || make())",
        ] {
            let content = format!("async function f() {{ {object}.run(); }}");
            assert!(!on_an_expression(&content), "{object}");
        }
    }

    #[test]
    fn a_call_in_a_method_of_a_name_belongs_to_it() {
        let content = "function L() {}\n\
                       L.prototype.each = function each() { each(); help(); };\n\
                       L.prototype = { drop() { help(); } };\n\
                       exports.go = function walk() { walk(); };\n\
                       function help() {}\n\
                       const h = function again() { again(); };\n";
        let found: Vec<(String, String, String)> = extract_calls(Path::new("a.js"), content, &[])
            .unwrap()
            .into_iter()
            .map(|e| (e.caller_name, e.callee_name, e.evidence))
            .collect();
        let expected = [
            ("L.each", "L.each", "call_expr:each() #own"),
            ("L.each", "help", "call_expr:help()"),
            ("L.drop", "help", "call_expr:help()"),
            ("<arrow>", "go", "call_expr:walk() #own"),
            ("h", "h", "call_expr:again() #own"),
        ]
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()));
        assert_eq!(found, expected);
    }

    /// The kinds of the calls of `load` in `content`, in order.
    fn load_calls(content: &str) -> Vec<CallKind> {
        extract_calls(Path::new("test.ts"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.callee_name == "load")
            .map(|e| e.call_kind)
            .collect()
    }

    #[test]
    fn a_call_of_a_parameter_or_local_is_a_call_of_a_value() {
        for content in [
            "function run(load: () => void) { load(); }",
            "function run({ load }: Props) { load(); }",
            "const run = load => load();",
            "function run() { const load = make(); load(); }",
            "function run() { const [a, load = x] = make(); if (a) { load(); } }",
            "function run() { if (x) { var load = make(); } load(); }",
            "function run() { const load = useCallback(() => {}); load(); }",
            "function run() { function load() {} return (load: F) => load(); }",
            "function run() { for (const load of all()) { load(); } }",
            "function run(load: F) { items.forEach(() => load()); }",
        ] {
            assert_eq!(load_calls(content), [CallKind::Dynamic], "{content}");
        }
    }

    #[test]
    fn a_call_that_no_local_reaches_stays_a_plain_call() {
        for content in [
            "function run() { load(); }",
            "const load = make(); function run() { load(); }",
            "function run() { { const load = 1; } load(); }",
            "function other(load: F) {} function run() { load(); }",
            "function run(x: { load: number }) { load(); }",
            "function run() { const { load: other } = make(); load(); }",
            "function run() { function load() {} load(); }",
            "function run() { const load = () => {}; items.forEach(() => load()); }",
            "function run() { const load = function () {}; load(); }",
            "function run() { function* load() {} load(); }",
            "function run(load: F) { const load2 = 1; { const load = async () => {}; load(); } }",
        ] {
            assert_eq!(load_calls(content), [CallKind::Direct], "{content}");
        }
    }

    /// The rows of `load` in `content`: its calls, then where it is handed over.
    fn load_rows(content: &str) -> Vec<&'static str> {
        extract_calls(Path::new("test.ts"), content, &[])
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
            ("function run(load: F) { load(); g(load); }", LOCAL),
            ("function run({ load }: P) { load(); g(load); }", LOCAL),
            ("function run({ a: load }: P) { load(); g(load); }", LOCAL),
            ("function run({ load: b }: P) { load(); g(load); }", FREE),
            ("function run([load = 1]: T) { load(); g(load); }", LOCAL),
            ("function run({ load = 1 }: P) { load(); g(load); }", LOCAL),
            ("function run(...load: T[]) { load(); g(load); }", LOCAL),
            ("const run = load => { load(); g(load); };", LOCAL),
            (
                "const run = function (load: F) { load(); g(load); };",
                LOCAL,
            ),
            ("class C { m(load: F) { load(); g(load); } }", LOCAL),
            (
                "function run(x = load) { load(); g(load); }",
                &["plain", "value", "value"],
            ),
            (
                "function run(load: F) { a.map(() => { load(); g(load); }); }",
                LOCAL,
            ),
            ("function run() { load(); g(load); const load = 1; }", LOCAL),
            (
                "function run() { const a = 1, load = 2; load(); g(load); }",
                LOCAL,
            ),
            (
                "function run() { { const load = 1; } load(); g(load); }",
                FREE,
            ),
            ("const load = 1; function run() { load(); g(load); }", FREE),
            (
                "function run() { if (x) { var load = 1; } load(); g(load); }",
                LOCAL,
            ),
            (
                "function run() { load(); g(load); function f() { var load = 1; } }",
                FREE,
            ),
            (
                "function run() { a.map(() => { var load = 1; }); load(); g(load); }",
                FREE,
            ),
            (
                "function run() { function load() {} load(); g(load); }",
                FREE,
            ),
            (
                "function run() { function* load() {} load(); g(load); }",
                FREE,
            ),
            (
                "function run() { const load = () => 1; load(); g(load); }",
                FREE,
            ),
            (
                "function run() { var load = async () => 1; load(); g(load); }",
                FREE,
            ),
            (
                "function run() { const load = (() => 1) as F; load(); g(load); }",
                FREE,
            ),
            (
                "function run() { const load = function () {}; load(); g(load); }",
                FREE,
            ),
            (
                "function run(load: F) { { const load = () => 1; load(); g(load); } }",
                FREE,
            ),
            (
                "function run() { const load = 1; { function load() {} load(); g(load); } }",
                FREE,
            ),
            (
                "function run() { function load() {} { const load = 1; load(); g(load); } }",
                LOCAL,
            ),
            // 0801: a local class, enum or namespace is no function.
            ("function run() { class load {} load(); g(load); }", LOCAL),
            ("function run() { enum load { A } load(); g(load); }", LOCAL),
            (
                "function run() { namespace load { export const a = 1; } load(); g(load); }",
                LOCAL,
            ),
            (
                "function run() { { class load {} } load(); g(load); }",
                FREE,
            ),
            // The own name of an expression holds inside it.
            (
                "function run() { const f = function load() { load(); g(load); }; }",
                LOCAL,
            ),
            (
                "function run() { const f = function* load() { load(); g(load); }; }",
                LOCAL,
            ),
            ("const C = class load { m() { load(); g(load); } };", LOCAL),
            (
                "function run() { const f = function load() {}; load(); g(load); }",
                FREE,
            ),
            (
                "function run() { const C = class load {}; load(); g(load); }",
                FREE,
            ),
            (
                "function run() { for (const load of all()) { load(); g(load); } }",
                LOCAL,
            ),
            (
                "function run() { for (load of all()) { load(); g(load); } }",
                FREE,
            ),
            (
                "function run() { for (var load of all()) {} load(); g(load); }",
                LOCAL,
            ),
            (
                "function run() { if (x) { for (var [load] in all()) {} } load(); g(load); }",
                LOCAL,
            ),
            (
                "function run() { for (const load of all()) {} load(); g(load); }",
                FREE,
            ),
            (
                "function run() { for (let load = 0; load < 1; ) { load(); g(load); } }",
                LOCAL,
            ),
            (
                "function run() { for (var load = 0; ; ) {} load(); g(load); }",
                LOCAL,
            ),
            (
                "function run() { try {} catch (load) { load(); g(load); } }",
                LOCAL,
            ),
            (
                "function run() { try {} catch (load) {} load(); g(load); }",
                FREE,
            ),
            (
                "function run() { switch (x) { case 1: const load = 1; break; case 2: load(); g(load); } }",
                LOCAL,
            ),
            (
                "function run() { load: for (;;) { load(); g(load); break load; } }",
                FREE,
            ),
            ("function run() { load(); h({ load }); }", FREE),
        ] {
            assert_eq!(load_rows(content), expected, "{content}");
        }
    }

    #[test]
    fn a_local_class_is_not_constructed_from_the_module() {
        let kinds = |content: &str| {
            extract_calls(Path::new("test.ts"), content, &[])
                .unwrap()
                .into_iter()
                .filter(|e| e.callee_name == "Load")
                .map(|e| e.call_kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds("function run() { class Load {} new Load(); }"),
            [CallKind::Dynamic]
        );
        // A variable can hold the class of a module.
        assert_eq!(
            kinds("function run() { const Load = require('./load'); new Load(); }"),
            [CallKind::MethodCall]
        );
        assert_eq!(
            kinds("function run() { new Load(); }"),
            [CallKind::MethodCall]
        );
    }

    #[test]
    fn a_local_of_a_require_is_handed_over_for_the_resolver() {
        let content = "function f(x, list) { const { go: i } = require('./a'); \
                       const m = require('./b').load; const n = make(); \
                       list.map(i); list.map(m); list.map(n); list.map(x); }";
        let values: Vec<_> = extract_calls(Path::new("test.ts"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|edge| edge.evidence.starts_with(VALUE_EVIDENCE))
            .map(|edge| (edge.callee_name, edge.call_kind))
            .collect();
        assert_eq!(
            values,
            [
                ("i".to_string(), CallKind::Dynamic),
                ("m".to_string(), CallKind::Dynamic)
            ]
        );
    }

    #[test]
    fn a_long_flat_function_is_read() {
        let body: String = (0..3_000)
            .map(|i| format!("    const v{i} = make();\n    g(v{i}, w{i});\n"))
            .collect();
        let content = format!("function run() {{\n{body}}}\n");
        let edges = extract_calls(Path::new("test.ts"), &content, &[]).unwrap();
        // Two calls and the one unbound name of each pair.
        assert_eq!(edges.len(), 9_000);
    }

    /// What `content` hands over by name, in the order of the text.
    fn values(content: &str) -> Vec<String> {
        extract_calls(Path::new("test.tsx"), content, &[])
            .unwrap()
            .into_iter()
            .filter_map(|e| e.evidence.strip_prefix("value:").map(str::to_string))
            .collect()
    }

    /// 0797: every place where a function can be handed over by name.
    #[test]
    fn a_name_that_stands_as_a_value_is_read() {
        for (content, expected) in [
            (
                "function run() { g(f, ...h); new Set(k); }",
                &["f", "k"][..],
            ),
            (
                "function run() { return { a: f, b, [c]: 1 }; }",
                &["f", "b"],
            ),
            (
                "function run() { const a = [f]; let x; x = g; x ||= h; }",
                &["f", "g", "h"],
            ),
            (
                "function run({ a = f } = {}) { const [b = g] = c(); }",
                &["f", "g"],
            ),
            ("const run = () => f;", &["f"]),
            (
                "function run() { if (a) { return f; } return x() ? g : h || k; }",
                &["f", "g", "h", "k"],
            ),
            (
                "async function run() { a((f), g as any, h!, await k, m satisfies F); }",
                &["f", "g", "h", "k", "m"],
            ),
            (
                "function Page() { return <Row onClose={close} x=\"a\">{child}</Row>; }",
                &["close"],
            ),
            (
                "function run() { addEventListener(\"click\", invalidate); }",
                &["invalidate"],
            ),
            // A local function is a symbol of the index, so it is meant.
            ("function run() { function f() {} g(f); }", &["f"]),
            ("function run() { g(f); } function other(f) {}", &["f"]),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    /// 0798: outside a function a value is read by the same rules; what the
    /// file gives out is none.
    #[test]
    fn a_value_outside_any_function_is_read() {
        for (content, expected) in [
            ("const list = [f]; register(g);", &["f", "g"][..]),
            ("Deno.test('x', () => { g(f); });", &["f"]),
            (
                "app.use(limiter); export const x = { a };",
                &["limiter", "a"],
            ),
            ("export default withAuth(handler);", &["handler"]),
            (
                "module.exports = { a, b: c }; exports.d = d; module.exports.e = e;",
                &[],
            ),
            ("exports = module.exports = f;", &[]),
            ("export default { a };\nexport default [b];", &[]),
            // A local of a block is no function of the file.
            ("if (x) { const f = make(); g(f); }", &[]),
            ("@f\nclass C { @g m() {} @a.h n = 1; }", &["f", "g"]),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    #[test]
    fn a_name_that_is_no_value_of_a_function_is_not_read() {
        for content in [
            "function run(f) { g(f); }",
            "function run() { const f = make(); g(f); }",
            "function run({ f }: P) { g(f); }",
            "function run() { items.map(f => g(f)); }",
            "function run() { try {} catch (f) { g(f); } }",
            "function run() { a.f; f.g(); typeof f; !f; if (f) {} f(); }",
            "function run() { let x: typeof f; x = 1 as unknown as G; }",
            "import { f } from './f';\nexport { g };\nexport default h;",
        ] {
            assert_eq!(values(content), Vec::<String>::new(), "{content}");
        }
    }

    #[test]
    fn test_extract_calls_named_function() {
        let content = r#"
            function helper(): number { return 1; }
            function caller(): number {
                return helper();
            }
        "#;

        let edges = extract_calls(Path::new("test.ts"), content, &[]).unwrap();
        let direct: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::Direct && e.callee_name == "helper")
            .collect();
        assert!(!direct.is_empty(), "should find a DIRECT call to helper");
        assert_eq!(direct[0].caller_name, "caller");
    }

    #[test]
    fn test_extract_calls_method() {
        let content = r#"
            function caller(): void {
                const obj = { greet() { return "hi"; } };
                obj.greet();
            }
        "#;

        let edges = extract_calls(Path::new("test.ts"), content, &[]).unwrap();
        let method: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::MethodCall && e.callee_name == "obj.greet")
            .collect();
        assert!(
            !method.is_empty(),
            "should find a METHOD_CALL to obj.greet (dotted form)"
        );
    }

    #[test]
    fn test_extract_calls_external_member_dotted() {
        // DoD-9: axios.get must be stored as dotted form, not bare "get".
        let content = r#"
            function caller(): void {
                axios.get(url);
            }
        "#;
        let edges = extract_calls(Path::new("test.ts"), content, &[]).unwrap();
        let get: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "axios.get")
            .collect();
        assert!(
            !get.is_empty(),
            "should store callee as axios.get, got: {:?}",
            edges.iter().map(|e| &e.callee_name).collect::<Vec<_>>()
        );
        assert!(
            edges.iter().all(|e| e.callee_name != "get"),
            "must not store bare get"
        );
    }

    #[test]
    fn test_extract_calls_new_expression() {
        let content = r#"
            class Service {}
            function caller(): Service {
                return new Service();
            }
        "#;

        let edges = extract_calls(Path::new("test.ts"), content, &[]).unwrap();
        let new_edge: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::MethodCall && e.callee_name == "Service")
            .collect();
        assert!(
            !new_edge.is_empty(),
            "should find a METHOD_CALL (new) for Service"
        );
        assert!(new_edge[0].evidence.contains("new"));
    }

    #[test]
    fn test_extract_calls_dynamic_callback() {
        let content = r#"
            function caller(): void {
                const cb = () => { };
                cb();
            }
        "#;

        let edges = extract_calls(Path::new("test.ts"), content, &[]).unwrap();
        let cb_edges: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "cb" || e.callee_name.contains("cb"))
            .collect();
        assert!(!cb_edges.is_empty(), "should find a call edge for cb()");
    }

    #[test]
    fn a_component_in_jsx_is_a_call() {
        let content =
            "function Page({ Slot }) { return <><Row /><Slot /><ui.Box><div /></ui.Box></>; }";
        for file in ["a.tsx", "a.jsx", "a.js"] {
            let calls: Vec<(String, CallKind)> = extract_calls(Path::new(file), content, &[])
                .unwrap()
                .into_iter()
                .map(|e| (e.callee_name, e.call_kind))
                .collect();
            assert_eq!(
                calls,
                [
                    ("Row".to_string(), CallKind::Direct),
                    ("Slot".to_string(), CallKind::Dynamic),
                    ("ui.Box".to_string(), CallKind::MethodCall),
                ],
                "{file}"
            );
        }
    }

    #[test]
    fn a_type_assertion_is_read_in_ts() {
        let content = "function run() { const x = <Foo>load(); after(); }";
        let calls = extract_calls(Path::new("a.ts"), content, &[]).unwrap();
        let names: Vec<&str> = calls.iter().map(|e| e.callee_name.as_str()).collect();
        assert_eq!(names, ["load", "after"]);
    }

    #[test]
    fn calls_of_minified_scripts_are_not_read() {
        let line = "function a(){b();c()}";
        let count =
            |file: &str, content: &str| extract_calls(Path::new(file), content, &[]).unwrap().len();
        assert_eq!(count("lib.min.js", line), 0);
        assert_eq!(count("lib.js", line), 2);
        let long = line.repeat(1_000);
        assert_eq!(count("bundle.js", &long), 0);
        assert_eq!(count("bundle.ts", &long), 2_000);
        let lines = format!("{line}\n").repeat(1_000);
        assert_eq!(count("bundle.js", &lines), 2_000);
        // A long string shortens no name; code beside it can still be shortened.
        let data = "x;".repeat(10_000);
        for string in [
            format!("\"{data}\""),
            format!("'{data}\\'{data}'"),
            format!("`{data}\n\"{data}`"),
            format!("`{data}${{1 + `{data}`}}`"),
        ] {
            assert_eq!(count("a.js", &format!("{line}\nx = {string};\n")), 2);
            assert_eq!(count("a.js", &format!("x = {string};{long}")), 0);
        }
        // Not strings: quotes in a comment or a pattern, and the code of `${..}`.
        for before in [
            "// don't\n",
            "// `\n",
            "/* it's */",
            "x = y.replace(/'/g, z);",
            "x = y.replace(/[`\"]/g, z);",
        ] {
            assert_eq!(count("a.js", &format!("{before}{long}")), 0, "{before}");
        }
        let code = "b() + ".repeat(5_000);
        assert_eq!(count("a.js", &format!("x = `a${{{code}1}}`;")), 0);
        // The lines of a string are no lines of code.
        let css = format!("{}\n", "a { color: red } ".repeat(10)).repeat(500);
        assert_eq!(count("a.js", &format!("{long}\nx = `{css}`;\n")), 0);
        let page = format!("{line}\nx = `{css}`;\ny = \"{}\";\n", data.repeat(10));
        for page in [page.replace('\n', "\r\n"), page] {
            assert_eq!(count("a.js", &page.repeat(2)), 4);
        }
        // A line of a template with code in it is a line of code.
        let row = format!("<tr class='{}'>${{b()}}</tr>\n", "x".repeat(120));
        let table = format!("{line}\nfunction t(){{ return `{}`; }}\n", row.repeat(100));
        assert_eq!(count("a.js", &table), 102);
        // Line ends of Windows are no code.
        let near = format!("{}1\n", "b();".repeat(27)).repeat(100);
        assert!(!is_minified(Path::new("a.js"), &near));
        assert!(!is_minified(Path::new("a.js"), &near.replace('\n', "\r\n")));
    }

    /// 0802: a function expression with a host goes by that, not by its own name.
    #[test]
    fn a_call_in_a_function_expression_has_its_host_as_caller() {
        for (content, expected) in [
            ("const h = function () { g(); };", "h"),
            ("const h = function other() { g(); };", "h"),
            ("const h = (function* () { g(); });", "h"),
            ("function outer() { const h = function () { g(); }; }", "h"),
            ("function* walk() { g(); }", "walk"),
            ("class C { run = function () { g(); }; }", "<arrow>"),
            ("export default function () { g(); }", "<arrow>"),
            ("exports.go = function go() { g(); };", "<arrow>"),
            (
                "function outer() { list.map(function () { g(); }); }",
                "outer",
            ),
            (
                "function outer() { list.map(function each() { g(); }); }",
                "each",
            ),
            (
                "function outer() { exports.go = function () { g(); }; }",
                "outer",
            ),
        ] {
            let callers: Vec<String> = extract_calls(Path::new("a.js"), content, &[])
                .unwrap()
                .into_iter()
                .filter(|e| e.callee_name == "g")
                .map(|e| e.caller_name)
                .collect();
            assert_eq!(callers, [expected], "{content}");
        }
    }

    /// The caller and the evidence of each call or use of `g` and `load`.
    fn load_uses(content: &str) -> Vec<(String, String)> {
        extract_calls(Path::new("a.js"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| matches!(e.callee_name.as_str(), "g" | "load"))
            .map(|e| (e.caller_name, e.evidence))
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(caller, evidence)| (caller.to_string(), evidence.to_string()))
            .collect()
    }

    /// 0814: in the function that the module is, its own name means itself.
    #[test]
    fn the_own_name_of_the_module_function_is_marked_inside_it() {
        let content = "module.exports = function load(a) { g(); load(a - 1); new load(); \
                       list.map(load); list.map(x => load(x)); };\n\
                       load();";
        assert_eq!(
            load_uses(content),
            pairs(&[
                ("<arrow>", "call_expr:g()"),
                ("<arrow>", "call_expr:load() #itself"),
                ("<arrow>", "new_expr:new load() #itself"),
                ("<arrow>", "call_expr:load() #itself"),
                ("<module>", "call_expr:load()"),
                ("<arrow>", "value:load #itself"),
            ])
        );
        for (content, evidence) in [
            // A local or a function of the name inside it is another one.
            (
                "module.exports = function load() { const load = make(); load(); };",
                "call_expr:load()",
            ),
            (
                "module.exports = function load() { function load() {} load(); };",
                "call_expr:load()",
            ),
        ] {
            assert_eq!(
                load_uses(content),
                pairs(&[("<arrow>", evidence)]),
                "{content}"
            );
        }
        // No module function: the name is a value, as before.
        let wrapped = "module.exports = wrap(function load() { load(); });";
        assert_eq!(load_calls(wrapped), [CallKind::Dynamic]);
    }

    /// 0814: `require('./a')(..)` calls the module.
    #[test]
    fn a_call_of_a_required_module_keeps_its_path() {
        let content = "function run() { require('./a')(1); require('pkg')(2); }";
        let calls: Vec<(CallKind, String)> = extract_calls(Path::new("a.js"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.callee_name.starts_with("require("))
            .map(|e| (e.call_kind, e.evidence))
            .collect();
        assert_eq!(
            calls,
            [
                (CallKind::Direct, "call_expr:require:./a".to_string()),
                (CallKind::Dynamic, "dynamic:require('pkg')".to_string()),
            ]
        );
    }
}
