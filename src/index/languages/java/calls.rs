use super::common::{
    field_text, is_type_kind, join_qualified, node_text, package_name, simple_type_name,
    skip_anonymous_or_enum_constant_body,
};
use super::facts::{JavaCall, JavaTarget, written_type};
use super::names::Scopes;
use crate::index::call_graph::{CallEdge, CallKind, JAVA_EVIDENCE, ResolutionStatus};
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::collections::HashMap;
use std::path::Path;
use tree_sitter::{Node, Parser};

struct TypeInfo {
    simple_name: String,
    type_qn: String,
    init_qn: String,
    ctor_count: usize,
}

/// What every call of one file is read with.
struct JavaFile<'a> {
    path: &'a Path,
    content: &'a str,
    package: &'a str,
    method_counts: &'a HashMap<String, usize>,
    types: &'a [TypeInfo],
}

enum CreationTypeKey {
    Simple(String),
    Scoped(Vec<String>),
}

pub fn extract_calls(path: &Path, content: &str, _symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    let mut parser = Parser::new();
    let language = tree_sitter_java::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let root = tree.root_node();
    let package = package_name(root, content);
    let mut method_counts: HashMap<String, usize> = HashMap::new();
    let mut types: Vec<TypeInfo> = Vec::new();
    let mut enclosing: Vec<String> = Vec::new();
    collect_inventory(
        root,
        content,
        &package,
        &mut enclosing,
        &mut method_counts,
        &mut types,
    );

    let mut edges = Vec::new();
    let file = JavaFile {
        path,
        content,
        package: &package,
        method_counts: &method_counts,
        types: &types,
    };
    let mut scopes = Scopes::new(content);
    collect_edges(&file, &mut scopes, root, &mut Vec::new(), &mut edges);

    edges.sort_by(|a, b| {
        a.caller_name
            .cmp(&b.caller_name)
            .then(a.callee_name.cmp(&b.callee_name))
            .then(a.evidence.cmp(&b.evidence))
    });
    Ok(edges)
}

fn collect_inventory(
    node: Node,
    content: &str,
    package: &str,
    enclosing: &mut Vec<String>,
    method_counts: &mut HashMap<String, usize>,
    types: &mut Vec<TypeInfo>,
) {
    let kind = node.kind();
    if is_type_kind(kind) {
        let name = field_text(node, "name", content);
        if !name.is_empty() {
            let type_qn = join_qualified(package, enclosing, &name);
            let init_qn = if type_qn.is_empty() {
                "<init>".to_string()
            } else {
                format!("{type_qn}.<init>")
            };
            types.push(TypeInfo {
                simple_name: name.clone(),
                type_qn,
                init_qn,
                ctor_count: count_constructors(node),
            });
            enclosing.push(name);
            walk_inventory_children(node, content, package, enclosing, method_counts, types);
            enclosing.pop();
            return;
        }
    }

    if kind == "method_declaration" {
        let name = field_text(node, "name", content);
        if !name.is_empty() {
            *method_counts.entry(name).or_insert(0) += 1;
        }
    }

    walk_inventory_children(node, content, package, enclosing, method_counts, types);
}

fn walk_inventory_children(
    node: Node,
    content: &str,
    package: &str,
    enclosing: &mut Vec<String>,
    method_counts: &mut HashMap<String, usize>,
    types: &mut Vec<TypeInfo>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if skip_anonymous_or_enum_constant_body(node, child) {
            continue;
        }
        collect_inventory(child, content, package, enclosing, method_counts, types);
    }
}

fn count_constructors(type_node: Node) -> usize {
    let Some(body) = type_node.child_by_field_name("body") else {
        return 0;
    };
    let mut count = 0;
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        if matches!(
            child.kind(),
            "constructor_declaration" | "compact_constructor_declaration"
        ) {
            count += 1;
        }
    }
    count
}

/// `above` holds the nodes above `node`, the root first; see
/// [`crate::index::syntax_tree::Surroundings`] for why the walk carries them.
fn collect_edges<'t>(
    file: &JavaFile,
    scopes: &mut Scopes,
    node: Node<'t>,
    above: &mut Vec<Node<'t>>,
    edges: &mut Vec<CallEdge>,
) {
    let edge = match node.kind() {
        "method_invocation" => method_invocation_edge(file, scopes, node, above),
        "object_creation_expression" => object_creation_edge(file, scopes, node, above),
        "explicit_constructor_invocation" => explicit_ctor_edge(file, node, above),
        _ => None,
    };
    edges.extend(edge);

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if skip_anonymous_or_enum_constant_body(node, child) {
            continue;
        }
        collect_edges(file, scopes, child, above, edges);
    }
    above.pop();
}

/// The types around a call, the innermost first.
fn types_around(above: &[Node], package: &str, content: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut found = Vec::new();
    for &parent in above {
        if is_type_kind(parent.kind()) {
            let name = field_text(parent, "name", content);
            if !name.is_empty() {
                found.push(join_qualified(package, &names, &name));
                names.push(name);
            }
        }
    }
    found.reverse();
    found
}

/// The evidence with what the file says of the call, for the resolver.
fn marked(evidence: String, call: &JavaCall) -> String {
    match serde_json::to_string(call) {
        Ok(facts) => format!("{evidence}{JAVA_EVIDENCE}{facts}"),
        Err(_) => evidence,
    }
}

fn argument_count(node: Node) -> usize {
    let Some(list) = node.child_by_field_name("arguments") else {
        return 0;
    };
    let mut cursor = list.walk();
    list.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .count()
}

fn method_invocation_edge(
    file: &JavaFile,
    scopes: &mut Scopes,
    node: Node,
    above: &[Node],
) -> Option<CallEdge> {
    let JavaFile {
        path,
        content,
        package,
        method_counts,
        ..
    } = *file;
    let name = field_text(node, "name", content);
    if name.is_empty() {
        return None;
    }
    let object = node.child_by_field_name("object");
    let (callee_name, status) = match object {
        None => unique_or_overload(&name, method_counts),
        Some(obj) if obj.kind() == "this" => unique_or_overload(&name, method_counts),
        Some(obj) => {
            let object_text = node_text(obj, content);
            if object_text.is_empty() {
                (format!("recv.{name}"), ResolutionStatus::Unresolved)
            } else {
                (
                    format!("{object_text}.{name}"),
                    ResolutionStatus::Unresolved,
                )
            }
        }
    };
    let call = JavaCall {
        within: types_around(above, package, content),
        name: name.clone(),
        args: argument_count(node),
        target: scopes.receiver(node, above),
    };
    Some(CallEdge {
        caller_name: enclosing_caller(node, above, package, content),
        caller_file: path.to_path_buf(),
        callee_name,
        callee_file: None,
        call_kind: CallKind::Direct,
        resolution_status: status,
        confidence: CallKind::Direct.default_confidence(),
        evidence: marked(format!("call_expr:{name}()"), &call),
        self_type: None,
        args: None,
        at: Some(node.start_byte()),
    })
}

fn unique_or_overload(
    name: &str,
    method_counts: &HashMap<String, usize>,
) -> (String, ResolutionStatus) {
    match method_counts.get(name).copied().unwrap_or(0) {
        1 => (name.to_string(), ResolutionStatus::Resolved),
        0 => (format!("{name}.external"), ResolutionStatus::Unresolved),
        _ => (format!("{name}.overload"), ResolutionStatus::Unresolved),
    }
}

fn creation_type_node(node: Node) -> Option<Node> {
    if let Some(ty) = node.child_by_field_name("type") {
        return Some(ty);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(ty) = child.child_by_field_name("type") {
            return Some(ty);
        }
    }
    None
}

fn creation_has_class_body(node: Node) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|c| c.kind() == "class_body")
}

fn creation_type_key(node: Node, content: &str) -> Option<CreationTypeKey> {
    if node.kind() == "generic_type" {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "type_arguments" {
                continue;
            }
            if child.kind() == "scoped_type_identifier" {
                return creation_type_key(child, content);
            }
            break;
        }
    }
    match node.kind() {
        "type_identifier" | "identifier" | "generic_type" => {
            let name = simple_type_name(node, content);
            if name.is_empty() {
                None
            } else {
                Some(CreationTypeKey::Simple(name))
            }
        }
        "scoped_type_identifier" => {
            let segments = scoped_type_segments(node, content);
            if segments.is_empty() {
                None
            } else {
                Some(CreationTypeKey::Scoped(segments))
            }
        }
        _ => None,
    }
}

fn scoped_type_segments(node: Node, content: &str) -> Vec<String> {
    let mut segments = Vec::new();
    collect_type_segments(node, content, &mut segments);
    segments
}

fn collect_type_segments(node: Node, content: &str, out: &mut Vec<String>) {
    let kind = node.kind();
    if kind == "type_arguments" || kind.contains("annotation") {
        return;
    }
    if matches!(kind, "type_identifier" | "identifier") {
        let name = node_text(node, content);
        if !name.is_empty() {
            out.push(name);
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_type_segments(child, content, out);
    }
}

fn type_qn_has_segment_suffix(type_qn: &str, package: &str, key: &[String]) -> bool {
    if key.is_empty() {
        return false;
    }
    let qn_segs: Vec<&str> = type_qn.split('.').filter(|seg| !seg.is_empty()).collect();
    if key.iter().map(String::as_str).eq(qn_segs.iter().copied()) {
        return true;
    }
    let pkg_segs: Vec<&str> = package.split('.').filter(|seg| !seg.is_empty()).collect();
    let type_path: &[&str] = if pkg_segs.is_empty() {
        qn_segs.as_slice()
    } else if qn_segs.len() >= pkg_segs.len() && qn_segs[..pkg_segs.len()] == pkg_segs[..] {
        &qn_segs[pkg_segs.len()..]
    } else {
        return false;
    };
    if key.len() > type_path.len() {
        return false;
    }
    let start = type_path.len() - key.len();
    key.iter()
        .map(String::as_str)
        .eq(type_path[start..].iter().copied())
}

fn creation_last_segment(key: &CreationTypeKey) -> String {
    match key {
        CreationTypeKey::Simple(name) => name.clone(),
        CreationTypeKey::Scoped(segments) => segments.last().cloned().unwrap_or_default(),
    }
}

fn object_creation_edge(
    file: &JavaFile,
    scopes: &mut Scopes,
    node: Node,
    above: &[Node],
) -> Option<CallEdge> {
    let JavaFile {
        path,
        content,
        package,
        types,
        ..
    } = *file;
    let type_node = creation_type_node(node)?;
    let key = creation_type_key(type_node, content)?;
    let last = creation_last_segment(&key);
    if last.is_empty() {
        return None;
    }
    let has_body = creation_has_class_body(node);
    let matches: Vec<&TypeInfo> = match &key {
        CreationTypeKey::Simple(name) => types.iter().filter(|t| t.simple_name == *name).collect(),
        CreationTypeKey::Scoped(segments) => types
            .iter()
            .filter(|t| type_qn_has_segment_suffix(&t.type_qn, package, segments))
            .collect(),
    };
    let (callee_name, status) = if !has_body && matches.len() == 1 && matches[0].ctor_count == 1 {
        (matches[0].init_qn.clone(), ResolutionStatus::Resolved)
    } else {
        (format!("new.{last}"), ResolutionStatus::Unresolved)
    };
    Some(CallEdge {
        caller_name: enclosing_caller(node, above, package, content),
        caller_file: path.to_path_buf(),
        callee_name,
        callee_file: None,
        call_kind: CallKind::Direct,
        resolution_status: status,
        confidence: CallKind::Direct.default_confidence(),
        evidence: marked(format!("new:{last}"), &{
            // `outer.new Inner()` names a member of another type.
            let qualified = node.child(0).is_none_or(|first| first.kind() != "new");
            let target = if qualified {
                JavaTarget::Unknown
            } else {
                scopes.construction(written_type(type_node, content), above)
            };
            JavaCall {
                within: types_around(above, package, content),
                name: "<init>".to_string(),
                args: argument_count(node),
                target,
            }
        }),
        self_type: None,
        args: None,
        at: Some(node.start_byte()),
    })
}

fn explicit_ctor_edge(file: &JavaFile, node: Node, above: &[Node]) -> Option<CallEdge> {
    let JavaFile {
        path,
        content,
        package,
        ..
    } = *file;
    let ctor = node.child_by_field_name("constructor")?;
    let which = match ctor.kind() {
        "this" => "this",
        "super" => "super",
        _ => return None,
    };
    Some(CallEdge {
        caller_name: enclosing_caller(node, above, package, content),
        caller_file: path.to_path_buf(),
        callee_name: format!("ctor.{which}"),
        callee_file: None,
        call_kind: CallKind::Direct,
        resolution_status: ResolutionStatus::Unresolved,
        confidence: CallKind::Direct.default_confidence(),
        evidence: format!("ctor:{which}"),
        self_type: None,
        args: None,
        at: Some(node.start_byte()),
    })
}

fn enclosing_caller(_node: Node, above: &[Node], package: &str, content: &str) -> String {
    let mut name: Option<String> = None;
    let mut types_inner_first: Vec<String> = Vec::new();
    for &parent in above.iter().rev() {
        match parent.kind() {
            "method_declaration" if name.is_none() => {
                let method = field_text(parent, "name", content);
                if !method.is_empty() {
                    name = Some(method);
                }
            }
            "constructor_declaration" | "compact_constructor_declaration" if name.is_none() => {
                name = Some("<init>".to_string());
            }
            kind if is_type_kind(kind) => {
                let type_name = field_text(parent, "name", content);
                if !type_name.is_empty() {
                    types_inner_first.push(type_name);
                }
            }
            _ => {}
        }
    }
    let Some(name) = name else {
        return "<file>".to_string();
    };
    if types_inner_first.is_empty() {
        return "<file>".to_string();
    }
    types_inner_first.reverse();
    join_qualified(package, &types_inner_first, &name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::call_graph::stored_evidence;
    use crate::index::languages::java::extract_symbols;
    use std::path::Path;

    #[test]
    fn unique_bare_save_resolved_receiver_unresolved() {
        let content = r#"
package com.example;
public class User {
  public void create() { save(); }
  private void save() {}
  public void other(User obj) { obj.save(); }
}
"#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let edges = extract_calls(Path::new("User.java"), content, &symbols).unwrap();
        let bare = edges
            .iter()
            .find(|e| e.callee_name == "save" && e.caller_name == "com.example.User.create")
            .expect("bare save");
        assert_eq!(bare.resolution_status, ResolutionStatus::Resolved);
        let recv = edges
            .iter()
            .find(|e| e.callee_name == "obj.save")
            .expect("obj.save");
        assert_eq!(recv.resolution_status, ResolutionStatus::Unresolved);
        assert_eq!(stored_evidence(&recv.evidence), "call_expr:save()");
    }

    #[test]
    fn overload_uses_dotted_callee() {
        let content = r#"
package com.example;
public class Store {
  public void save() {}
  public void save(int code) {}
  public void callOn() { save(); }
}
"#;
        let symbols = extract_symbols(content).unwrap().unwrap();
        let edges = extract_calls(Path::new("Store.java"), content, &symbols).unwrap();
        let overload = edges
            .iter()
            .find(|e| e.callee_name == "save.overload")
            .expect("overload encoding");
        assert_eq!(overload.resolution_status, ResolutionStatus::Unresolved);
        assert_eq!(overload.caller_name, "com.example.Store.callOn");
    }

    #[test]
    fn new_zero_one_two_constructors() {
        let zero = r#"
package com.example;
public class A {}
class Uses { void m() { new A(); } }
"#;
        let one = r#"
package com.example;
public class B { B() {} }
class Uses { void m() { new B(); } }
"#;
        let two = r#"
package com.example;
public class C { C() {} C(int x) {} }
class Uses { void m() { new C(); } }
"#;
        let path = Path::new("T.java");
        let z = extract_calls(path, zero, &[]).unwrap();
        assert!(z.iter().any(
            |e| e.callee_name == "new.A" && e.resolution_status == ResolutionStatus::Unresolved
        ));
        let o = extract_calls(path, one, &[]).unwrap();
        assert!(
            o.iter().any(|e| {
                e.callee_name == "com.example.B.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "unique ctor; edges={o:?}"
        );
        let t = extract_calls(path, two, &[]).unwrap();
        assert!(t.iter().any(
            |e| e.callee_name == "new.C" && e.resolution_status == ResolutionStatus::Unresolved
        ));
    }

    #[test]
    fn generic_new_uses_constructed_type_not_type_argument() {
        let content = r#"
package com.example;
public class Box { Box() {} }
class Inner { Inner() {} }
class Uses { void m() { new Box<Inner>(); new com.example.Box<Inner>(); } }
"#;
        let edges = extract_calls(Path::new("T.java"), content, &[]).unwrap();
        let box_hits: Vec<_> = edges
            .iter()
            .filter(|e| e.callee_name == "com.example.Box.<init>")
            .collect();
        assert_eq!(
            box_hits.len(),
            2,
            "both generic news resolve to Box.<init>; edges={edges:?}"
        );
        assert!(
            box_hits
                .iter()
                .all(|e| e.resolution_status == ResolutionStatus::Resolved)
        );
        assert!(
            edges.iter().all(
                |e| e.callee_name != "com.example.Inner.<init>" && e.callee_name != "new.Inner"
            ),
            "type argument Inner must not become the constructed type; edges={edges:?}"
        );
    }

    #[test]
    fn anonymous_and_enum_constant_bodies_do_not_emit_calls() {
        let content = r#"
package com.example;
public class Host {
  void run() {}
  void save() {}
  void start() {
    Runnable r = new Runnable() {
      public void run() { save(); }
    };
  }
}
enum Color {
  RED {
    void run() { save(); }
  };
  void save() {}
  void run() {}
}
"#;
        let edges = extract_calls(Path::new("Host.java"), content, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.caller_name == "com.example.Host.start"
                    && e.callee_name == "new.Runnable"
                    && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "anonymous new still records unresolved new.Runnable; edges={edges:?}"
        );
        assert!(
            edges
                .iter()
                .all(|e| e.caller_name != "run" && !e.caller_name.ends_with(".run")),
            "anonymous / enum-constant run() bodies must not emit calls; edges={edges:?}"
        );
        assert!(
            edges.iter().all(|e| {
                e.callee_name != "save"
                    && e.callee_name != "save.overload"
                    && e.callee_name != "save.external"
            }),
            "skipped bodies must not emit save; edges={edges:?}"
        );
    }

    #[test]
    fn nested_anonymous_argument_does_not_demote_outer_new() {
        let content = r#"
package com.example;
class Listener { Listener() {} }
class Button { Button() {} }
class Uses {
  void m() {
    new Button(new Listener() { });
  }
}
"#;
        let edges = extract_calls(Path::new("T.java"), content, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.Button.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "unique Button must still resolve when an argument is anonymous; edges={edges:?}"
        );
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Listener"
                    && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "anonymous Listener stays unresolved; edges={edges:?}"
        );
    }

    #[test]
    fn qualifying_anonymous_outer_does_not_demote_inner_new() {
        let content = r#"
package com.example;
class Outer {
  class Inner { Inner() {} }
}
class Uses {
  void m() {
    new Outer() { }.new Inner();
  }
}
"#;
        let edges = extract_calls(Path::new("T.java"), content, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.Outer.Inner.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "unique Inner must resolve after qualifying anonymous Outer; edges={edges:?}"
        );
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Outer" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "anonymous Outer stays unresolved; edges={edges:?}"
        );
    }

    #[test]
    fn constructor_caller_is_init() {
        let content = r#"
package com.example;
public class User {
  User() { save(); }
  void save() {}
}
"#;
        let edges = extract_calls(Path::new("User.java"), content, &[]).unwrap();
        let edge = edges
            .iter()
            .find(|e| e.callee_name == "save")
            .expect("save");
        assert_eq!(edge.caller_name, "com.example.User.<init>");
    }

    #[test]
    fn distinct_constructor_callers_keep_qualified_init() {
        let content = r#"
package com.example;
class A { A() { aOnly(); } void aOnly() {} }
class B { B() { bOnly(); } void bOnly() {} }
"#;
        let edges = extract_calls(Path::new("Pair.java"), content, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.caller_name == "com.example.A.<init>"
                    && e.callee_name == "aOnly"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "A.<init> calls aOnly; edges={edges:?}"
        );
        assert!(
            edges.iter().any(|e| {
                e.caller_name == "com.example.B.<init>"
                    && e.callee_name == "bOnly"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "B.<init> calls bOnly; edges={edges:?}"
        );
    }

    #[test]
    fn initializer_without_method_reports_file() {
        let content = r#"
package com.example;
class Host {
  { save(); }
  void save() {}
}
"#;
        let edges = extract_calls(Path::new("Host.java"), content, &[]).unwrap();
        assert!(
            edges
                .iter()
                .any(|e| e.caller_name == "<file>" && e.callee_name == "save"),
            "instance initializer has no enclosing method; edges={edges:?}"
        );
    }

    #[test]
    fn explicit_this_and_super_use_qualified_init_caller() {
        let content = r#"
package com.example;
class Base { Base(int x) {} }
class Child extends Base {
  Child() { this(1); }
  Child(int x) { super(x); }
}
"#;
        let edges = extract_calls(Path::new("Child.java"), content, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.caller_name == "com.example.Child.<init>" && e.callee_name == "ctor.this"
            }),
            "this() caller is the enclosing <init>; edges={edges:?}"
        );
        assert!(
            edges.iter().any(|e| {
                e.caller_name == "com.example.Child.<init>" && e.callee_name == "ctor.super"
            }),
            "super() caller is the enclosing <init>; edges={edges:?}"
        );
    }

    #[test]
    fn zero_same_file_defs_use_external_not_overload() {
        let content = r#"
package com.example;
class Uses {
  void m() { max(); this.max(); }
}
"#;
        let edges = extract_calls(Path::new("Uses.java"), content, &[]).unwrap();
        let external: Vec<_> = edges
            .iter()
            .filter(|e| {
                e.callee_name == "max.external"
                    && e.resolution_status == ResolutionStatus::Unresolved
                    && stored_evidence(&e.evidence) == "call_expr:max()"
            })
            .collect();
        assert_eq!(
            external.len(),
            2,
            "bare max() and this.max() are both external; edges={edges:?}"
        );
        assert!(
            edges.iter().all(|e| e.callee_name != "max.overload"),
            "count 0 must not be overload; edges={edges:?}"
        );
    }

    // 0481 lock name. The package rule is scoped_new_package_segment_is_not_a_type_suffix.
    #[test]
    fn scoped_new_matches_type_qn_segment_suffix() {
        let path = Path::new("T.java");
        let other_box = r#"
package com.example;
class Box { Box() {} }
class Uses { void m() { new com.other.Box(); } }
"#;
        let edges = extract_calls(path, other_box, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Box" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "com.other.Box must not bind local Box; edges={edges:?}"
        );
        assert!(
            edges
                .iter()
                .all(|e| e.callee_name != "com.example.Box.<init>"),
            "local Box.<init> must not win; edges={edges:?}"
        );

        let both = r#"
package com.example;
class Host { class Inner { Inner() {} } }
class Other { class Inner { Inner() {} } }
class Uses { void m() { new Other.Inner(); } }
"#;
        let edges = extract_calls(path, both, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.Other.Inner.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "Other.Inner binds the suffix type; edges={edges:?}"
        );

        let host_only = r#"
package com.example;
class Host { class Inner { Inner() {} } }
class Uses { void m() { new Other.Inner(); } }
"#;
        let edges = extract_calls(path, host_only, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Inner" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "Other.Inner with only Host.Inner stays unresolved; edges={edges:?}"
        );

        let not_other = r#"
package com.example;
class NotOther { class Inner { Inner() {} } }
class Uses { void m() { new Other.Inner(); } }
"#;
        let edges = extract_calls(path, not_other, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Inner" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "NotOther.Inner must not match Other.Inner; edges={edges:?}"
        );
        assert!(
            edges
                .iter()
                .all(|e| e.callee_name != "com.example.NotOther.Inner.<init>"),
            "segment suffix must not use ends_with; edges={edges:?}"
        );

        let anon = r#"
package com.example;
class Box { Box() {} }
class Uses { void m() { new com.example.Box() { }; } }
"#;
        let edges = extract_calls(path, anon, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Box" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "direct class_body keeps new unresolved; edges={edges:?}"
        );

        let generic_inner = r#"
package com.example;
class Outer { class Inner { Inner() {} } }
class Uses { void m() { new Outer<String>.Inner(); } }
"#;
        let edges = extract_calls(path, generic_inner, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.Outer.Inner.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "Outer<String>.Inner skips the type argument; edges={edges:?}"
        );
        assert!(
            edges.iter().all(|e| e.callee_name != "new.String"),
            "String is not a segment; edges={edges:?}"
        );
    }

    #[test]
    fn scoped_new_package_segment_is_not_a_type_suffix() {
        let path = Path::new("T.java");

        let package_tail = r#"
package com.example;
class Box { Box() {} }
class Uses { void m() { new example.Box(); } }
"#;
        let edges = extract_calls(path, package_tail, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Box" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "package tail new example.Box() stays unresolved; edges={edges:?}"
        );
        assert!(
            edges
                .iter()
                .all(|e| e.callee_name != "com.example.Box.<init>"),
            "package tail must not bind com.example.Box; edges={edges:?}"
        );

        let nested_and_full = r#"
package com.example;
class example { class Box { Box() {} } }
class Uses { void m() { new example.Box(); new com.example.example.Box(); } }
"#;
        let edges = extract_calls(path, nested_and_full, &[]).unwrap();
        let nested_hits = edges
            .iter()
            .filter(|e| {
                e.callee_name == "com.example.example.Box.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            })
            .count();
        assert_eq!(
            nested_hits, 2,
            "nested example.Box and its full name both resolve; edges={edges:?}"
        );

        let both_boxes = r#"
package com.example;
class Box { Box() {} }
class example { class Box { Box() {} } }
class Uses { void m() { new example.Box(); } }
"#;
        let edges = extract_calls(path, both_boxes, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.example.Box.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "both types: nested example.Box resolves; edges={edges:?}"
        );
        assert!(
            edges
                .iter()
                .all(|e| e.callee_name != "com.example.Box.<init>"),
            "both types: top-level Box must not bind; edges={edges:?}"
        );

        let middle_under_outer = r#"
package com.example;
class Outer { class Middle { class Inner { Inner() {} } } }
class Uses { void m() { new Middle.Inner(); } }
"#;
        let edges = extract_calls(path, middle_under_outer, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.Outer.Middle.Inner.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "Middle.Inner binds Outer.Middle.Inner; edges={edges:?}"
        );

        let package_middle = r#"
package com.example;
class Middle { class Inner { Inner() {} } }
class Uses { void m() { new example.Middle.Inner(); } }
"#;
        let edges = extract_calls(path, package_middle, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Inner" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "example.Middle.Inner stays unresolved; edges={edges:?}"
        );
        assert!(
            edges
                .iter()
                .all(|e| e.callee_name != "com.example.Middle.Inner.<init>"),
            "example.Middle.Inner must not bind through the package; edges={edges:?}"
        );

        let two_middles = r#"
package com.example;
class Outer { class Middle { class Inner { Inner() {} } } }
class Middle { class Inner { Inner() {} } }
class Uses { void m() { new Middle.Inner(); } }
"#;
        let edges = extract_calls(path, two_middles, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Inner" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "two Middle.Inner paths stay unresolved; edges={edges:?}"
        );
        assert!(
            edges.iter().all(|e| {
                e.callee_name != "com.example.Outer.Middle.Inner.<init>"
                    && e.callee_name != "com.example.Middle.Inner.<init>"
            }),
            "two Middle.Inner paths bind neither init; edges={edges:?}"
        );

        let unpackaged_box = r#"
class Box { Box() {} }
class Uses { void m() { new example.Box(); } }
"#;
        let edges = extract_calls(path, unpackaged_box, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "new.Box" && e.resolution_status == ResolutionStatus::Unresolved
            }),
            "unpackaged example.Box stays unresolved; edges={edges:?}"
        );
        assert!(
            edges.iter().all(|e| e.callee_name != "Box.<init>"),
            "unpackaged example.Box must not bind Box; edges={edges:?}"
        );

        let unpackaged_nested = r#"
class example { class Box { Box() {} } }
class Uses { void m() { new example.Box(); } }
"#;
        let edges = extract_calls(path, unpackaged_nested, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "example.Box.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "unpackaged nested example.Box resolves; edges={edges:?}"
        );

        let plain_full_name = r#"
package com.example;
class Box { Box() {} }
class Uses { void m() { new com.example.Box(); } }
"#;
        let edges = extract_calls(path, plain_full_name, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.Box.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "plain new com.example.Box() resolves; edges={edges:?}"
        );

        let member_example = r#"
package com.example;
class Box { Box() {} }
class Outer { class example { class Box { Box() {} } } }
class Uses { void m() { new example.Box(); } }
"#;
        let edges = extract_calls(path, member_example, &[]).unwrap();
        assert!(
            edges.iter().any(|e| {
                e.callee_name == "com.example.Outer.example.Box.<init>"
                    && e.resolution_status == ResolutionStatus::Resolved
            }),
            "Outer.example.Box is the type-path match; edges={edges:?}"
        );
        assert!(
            edges
                .iter()
                .all(|e| e.callee_name != "com.example.Box.<init>"),
            "Outer.example.Box must not bind top-level Box; edges={edges:?}"
        );
    }

    #[test]
    fn java_scoped_new_doc_locks_the_package_rule() {
        let doc = include_str!("../../../../docs/Call-Resolution.md");
        assert!(
            doc.contains("new example.Box()"),
            "doc must name the package-segment example"
        );
        assert!(
            doc.contains("after the file package"),
            "doc must state the type path after the file package"
        );
        assert!(
            !doc.contains("suffix of that type's qualified name"),
            "doc must not keep the old qualified-name suffix sentence"
        );
    }
}
