use super::common::{
    extract_selector_field, extract_selector_operand, find_enclosing_function, node_text,
};
use super::names::{GoNames, default_package_name};
use super::receivers::Receivers;
use crate::index::call_graph::{
    CallEdge, CallKind, GO_EVIDENCE, GO_RECEIVER_EVIDENCE, ResolutionStatus,
};
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::path::Path;
use tree_sitter::{Node, Parser};

pub fn extract_calls(path: &Path, content: &str, _symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    let mut parser = Parser::new();
    let language = tree_sitter_go::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let (names, declared) = GoNames::with_declarations(tree.root_node(), content);
    let receivers = Receivers {
        names: &names,
        declared: &declared,
        content,
    };

    let mut edges = Vec::new();
    collect_go_call_edges(
        path,
        tree.root_node(),
        &mut Vec::new(),
        &receivers,
        &mut edges,
    );

    // Deterministic order for stable index output
    edges.sort_by(|a, b| {
        a.caller_name
            .cmp(&b.caller_name)
            .then(a.callee_name.cmp(&b.callee_name))
            .then(a.evidence.cmp(&b.evidence))
    });

    Ok(edges)
}

/// What a call calls, as the syntax says it.
enum Callee<'t> {
    Name(Node<'t>),
    /// `x.f`, with the nodes of both.
    Selector(Node<'t>),
    /// `f[T](..)` or `x.f[T](..)`, which can also be an index. The first node
    /// is what is indexed, the second the whole.
    Generic(Node<'t>, Node<'t>),
    Value(Node<'t>),
}

/// The callee of `node`, when it is a call.
fn callee_of(node: Node<'_>) -> Option<Callee<'_>> {
    // `f[A, B](x)` reads as a conversion to a generic type.
    if node.kind() == "type_conversion_expression" {
        let generic = node.child_by_field_name("type")?;
        if generic.kind() != "generic_type" {
            return None;
        }
        let named = generic.child_by_field_name("type")?;
        return Some(Callee::Generic(named, generic));
    }
    if node.kind() != "call_expression" {
        return None;
    }
    let function = node.child_by_field_name("function")?;
    let generic = match function.kind() {
        "identifier" => {
            return Some(if node.child_by_field_name("type_arguments").is_some() {
                Callee::Generic(function, function)
            } else {
                Callee::Name(function)
            });
        }
        "selector_expression" => return Some(Callee::Selector(function)),
        // `fs[0]()` is no generic call.
        "index_expression" => function
            .child_by_field_name("index")
            .filter(|index| !index.kind().ends_with("_literal"))
            .and_then(|_| function.child_by_field_name("operand")),
        "type_instantiation_expression" => function.child_by_field_name("type"),
        _ => None,
    };
    Some(match generic {
        Some(named) => Callee::Generic(named, function),
        None => Callee::Value(function),
    })
}

/// The two names of `x.f`, when `x` is one name.
fn package_and_name<'c>(node: Node, content: &'c str) -> Option<(&'c str, &'c str)> {
    let (x, f) = match node.kind() {
        "selector_expression" => ("operand", "field"),
        "qualified_type" => ("package", "name"),
        _ => return None,
    };
    let x = node.child_by_field_name(x)?;
    let f = node.child_by_field_name(f)?;
    if !matches!(x.kind(), "identifier" | "package_identifier") {
        return None;
    }
    Some((
        x.utf8_text(content.as_bytes()).ok()?,
        f.utf8_text(content.as_bytes()).ok()?,
    ))
}

/// The mark of the imports that `x` of `x.f` can be, and the name to store.
/// `None` when no import can be `x`.
fn package_mark(names: &GoNames, x: &str, f: &str, at: usize) -> Option<(String, String)> {
    let imports = names.imports_of(x, at);
    if imports.is_empty() {
        return None;
    }
    let mut mark = format!("{GO_EVIDENCE}{x}");
    let mut named = false;
    for import in imports {
        let (alias, path) = (import.alias.is_some(), &import.path);
        mark.push(' ');
        if alias {
            mark.push('=');
        }
        mark.push_str(path);
        named |= alias || default_package_name(path) == x;
    }
    if names.unsure() {
        mark.push_str(" .");
    }
    let callee = if named {
        format!("{x}.{f}")
    } else {
        f.to_string()
    };
    Some((mark, callee))
}

/// The call of a plain name. A local one is a value.
fn plain_call(names: &GoNames, name: &str, at: usize) -> (String, CallKind, String) {
    if names.is_local(name, at) {
        let evidence = format!("dynamic:{name}");
        return (name.to_string(), CallKind::Dynamic, evidence);
    }
    let mut evidence = format!("call_expr:{name}()");
    let mut dots = names.dot_imports().peekable();
    if dots.peek().is_some() {
        evidence.push_str(GO_EVIDENCE);
        evidence.push('.');
        for path in dots {
            evidence.push(' ');
            evidence.push_str(path);
        }
    }
    (name.to_string(), CallKind::Direct, evidence)
}

fn value_call(node: Node, content: &str) -> Option<(String, CallKind, String)> {
    let text = node_text(node, content);
    let evidence = format!("dynamic:{text}");
    (!text.is_empty()).then_some((text, CallKind::Dynamic, evidence))
}

/// The callee name, the kind and the evidence of a call.
fn edge_parts<'t>(
    callee: Callee<'t>,
    at: usize,
    receivers: &Receivers<'_, 't>,
) -> Option<(String, CallKind, String)> {
    let (names, content) = (receivers.names, receivers.content);
    match callee {
        Callee::Name(node) => {
            let name = node_text(node, content);
            (!name.is_empty()).then(|| plain_call(names, &name, at))
        }
        Callee::Selector(node) => {
            let field = extract_selector_field(node, content);
            if field.is_empty() {
                return None;
            }
            let full = node_text(node, content);
            let operand = extract_selector_operand(node, content);
            let package = package_and_name(node, content)
                .and_then(|_| package_mark(names, &operand, &field, at));
            let (mark, callee) = package.unwrap_or_else(|| (String::new(), field));
            let mut evidence = format!("method_call:{full}{mark}");
            // What the method is called on, unless it is surely an import.
            let surely_import = mark.contains(" =");
            if !surely_import
                && let Some(receiver) = node
                    .child_by_field_name("operand")
                    .and_then(|operand| receivers.stored(operand))
            {
                evidence.push_str(GO_RECEIVER_EVIDENCE);
                evidence.push_str(&receiver);
            }
            Some((callee, CallKind::MethodCall, evidence))
        }
        Callee::Generic(named, whole) => {
            if matches!(named.kind(), "identifier" | "type_identifier") {
                let name = node_text(named, content);
                return if names.is_local(&name, at) {
                    value_call(whole, content)
                } else {
                    Some(plain_call(names, &name, at))
                };
            }
            // A method has no type arguments: only a package gives `x.f[T]`.
            let package = package_and_name(named, content).and_then(|(x, f)| {
                let (mark, _) = package_mark(names, x, f, at)?;
                let evidence = format!("generic_call:{x}.{f}{mark}");
                Some((format!("{x}.{f}"), CallKind::MethodCall, evidence))
            });
            package.or_else(|| value_call(whole, content))
        }
        Callee::Value(node) => value_call(node, content),
    }
}

/// `above` holds the nodes above `node`, the root first; see
/// [`crate::index::syntax_tree::Surroundings`] for why the walk carries them.
fn collect_go_call_edges<'t>(
    path: &Path,
    node: Node<'t>,
    above: &mut Vec<Node<'t>>,
    receivers: &Receivers<'_, 't>,
    edges: &mut Vec<CallEdge>,
) {
    let content = receivers.content;
    if let Some(callee) = callee_of(node)
        && let Some((callee_name, call_kind, evidence)) =
            edge_parts(callee, node.start_byte(), receivers)
    {
        // A selector of a value is a method call, taken as one of the package.
        let resolved = match call_kind {
            CallKind::Direct => true,
            CallKind::MethodCall => !callee_name.contains('.'),
            _ => false,
        };
        edges.push(CallEdge {
            caller_name: find_enclosing_function(node, above, content),
            caller_file: path.to_path_buf(),
            callee_name,
            callee_file: None,
            confidence: call_kind.default_confidence(),
            call_kind,
            resolution_status: if resolved {
                ResolutionStatus::Resolved
            } else {
                ResolutionStatus::Unresolved
            },
            evidence,
            self_type: None,
            args: None,
            at: Some(node.start_byte()),
        });
    }

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_go_call_edges(path, child, above, receivers, edges);
    }
    above.pop();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::call_graph::stored_evidence;
    use crate::index::languages::go::extract_symbols;
    use std::path::Path;

    #[test]
    fn resolved_local_call_and_unresolved_cross_package() {
        let content = r#"
package demo

import "fmt"

func helper() int {
    return 42
}

func caller() {
    _ = helper()
    fmt.Println("hi")
}
"#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let edges = extract_calls(Path::new("demo.go"), content, &symbols).unwrap();

        let local: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "helper" && e.call_kind == CallKind::Direct)
            .collect();
        assert!(!local.is_empty(), "should find DIRECT call to helper");
        assert_eq!(local[0].caller_name, "caller");
        assert_eq!(local[0].resolution_status, ResolutionStatus::Resolved);

        let cross: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| {
                e.callee_name == "fmt.Println"
                    || (e.callee_name == "Println" && e.evidence.contains("fmt"))
            })
            .collect();
        assert!(
            !cross.is_empty(),
            "should find cross-package call to fmt.Println; edges={edges:?}"
        );
        assert_eq!(cross[0].resolution_status, ResolutionStatus::Unresolved);
    }

    #[test]
    fn method_call_on_local_receiver_resolved() {
        let content = r#"
package demo

type S struct{}

func (s *S) Work() {}

func caller() {
    var s S
    s.Work()
}
"#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let edges = extract_calls(Path::new("demo.go"), content, &symbols).unwrap();
        let method: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::MethodCall && e.callee_name == "Work")
            .collect();
        assert!(!method.is_empty(), "should find METHOD_CALL to Work");
        assert_eq!(method[0].resolution_status, ResolutionStatus::Resolved);
    }

    #[test]
    fn names_that_are_local_and_generic_calls() {
        let content = r#"
package demo

import (
    "m/api"
    "m/config"
    u "m/my-util"
    . "m/dot"
)

func caller(run func()) {
    run()
    config := config.Load()
    config.Get()
    api.G[int]()
    api.H[int, string](1)
    u.Small[T](1)
    local[int](2)
    handlers[0]()
}
"#;
        let edges = extract_calls(Path::new("demo.go"), content, &[]).unwrap();
        let found: Vec<(&str, &str, &str)> = edges
            .iter()
            .map(|e| {
                let evidence = stored_evidence(&e.evidence);
                (e.callee_name.as_str(), e.call_kind.as_str(), evidence)
            })
            .collect();
        let expected = [
            ("Get", "METHOD_CALL", "method_call:config.Get"),
            ("api.G", "METHOD_CALL", "generic_call:api.G"),
            ("api.H", "METHOD_CALL", "generic_call:api.H"),
            ("config.Load", "METHOD_CALL", "method_call:config.Load"),
            ("handlers[0]", "DYNAMIC", "dynamic:handlers[0]"),
            ("local", "DIRECT", "call_expr:local()"),
            ("run", "DYNAMIC", "dynamic:run"),
            ("u.Small", "METHOD_CALL", "generic_call:u.Small"),
        ];
        assert_eq!(found, expected);
        // The receiver stands after the imports.
        let get = edges.iter().find(|e| e.callee_name == "Get").unwrap();
        assert!(
            get.evidence.contains(" #gorecv:{") && !get.evidence.contains(" #go:"),
            "{}",
            get.evidence
        );
        let local = edges.iter().find(|e| e.callee_name == "local").unwrap();
        assert!(
            local.evidence.ends_with(" #go:. m/dot"),
            "{}",
            local.evidence
        );
    }
}
