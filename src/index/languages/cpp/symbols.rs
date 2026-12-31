use super::common::{
    cpp_declarator_name, enclosing_type_name, is_nested_in_function_scope, is_public_name,
    node_text,
};
use crate::index::resolve::{
    META_C_DECLARATION, META_C_INTERNAL, META_C_OUTSIDE, META_C_SCOPE, UNKNOWN_SCOPE,
};
use crate::index::symbols::{Symbol, SymbolKind};
use miette::{IntoDiagnostic, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

pub fn extract_symbols(content: &str) -> Result<Option<Vec<Symbol>>> {
    let mut parser = Parser::new();
    let language = tree_sitter_cpp::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let mut symbols = Vec::new();
    let walk = Walk {
        content,
        lost_from: namespace_lost_from(tree.root_node(), content),
    };
    collect_cpp_symbols(tree.root_node(), &mut Vec::new(), walk, &mut symbols);

    // Deterministic order for stable index output
    symbols.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then(a.kind.as_str().cmp(b.kind.as_str()))
            .then(
                a.qualified_name
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.qualified_name.as_deref().unwrap_or("")),
            )
            // The rows of one name in a file become one, and the last one wins:
            // the definition, and of two the one that other files can call.
            .then(is_declaration(b).cmp(&is_declaration(a)))
            .then(is_internal(b).cmp(&is_internal(a)))
    });
    // Only now: the order needs what each row says for itself.
    share_marks(&mut symbols);

    Ok(Some(symbols))
}

/// What the walk through a file needs beside the nodes.
#[derive(Clone, Copy)]
struct Walk<'c> {
    content: &'c str,
    lost_from: Option<usize>,
}

/// Where the parser can have lost the namespace of what follows: behind the
/// first place that it cannot read, in a file that opened a namespace before.
/// The two branches of an `#if` that open one brace each are such a place.
fn namespace_lost_from(root: Node, content: &str) -> Option<usize> {
    if !root.has_error() {
        return None;
    }
    let mut offset = 0;
    let mut opened = None;
    for line in content.split_inclusive('\n') {
        let text = line.trim_start();
        let text = text.strip_prefix("inline ").unwrap_or(text);
        if let Some(name) = text.strip_prefix("namespace ")
            && !name.trim_start().starts_with('{')
            && !name.contains('=')
        {
            opened = Some(offset);
            break;
        }
        offset += line.len();
    }
    let mut unread = root;
    while !unread.is_error() && !unread.is_missing() {
        let mut cursor = unread.walk();
        let inner = unread
            .children(&mut cursor)
            .find(|child| child.has_error() || child.is_missing());
        let Some(inner) = inner else {
            break;
        };
        unread = inner;
    }
    Some(opened?.max(unread.start_byte()))
}

fn is_declaration(symbol: &Symbol) -> bool {
    symbol.metadata.contains_key(META_C_DECLARATION)
}

fn is_internal(symbol: &Symbol) -> bool {
    symbol.metadata.contains_key(META_C_INTERNAL)
}

/// What the rows of one function of a file say together (0868): it is only
/// declared when none of them has a body, and it is internal when one of them is,
/// as after a `static` prototype. Functions of two namespaces are two.
fn share_marks(symbols: &mut [Symbol]) {
    let key = |symbol: &Symbol| {
        let scope = symbol.metadata.get(META_C_SCOPE);
        (
            symbol.name.clone(),
            symbol.kind.as_str().to_string(),
            symbol.qualified_name.clone(),
            scope.filter(|scope| *scope != UNKNOWN_SCOPE).cloned(),
        )
    };
    let is_function =
        |symbol: &Symbol| matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method);
    // Whether all of them only declare it, and whether one is internal.
    let mut together = HashMap::new();
    for symbol in symbols.iter().filter(|symbol| is_function(symbol)) {
        let (declared, internal) = together.entry(key(symbol)).or_insert((true, false));
        *declared &= is_declaration(symbol);
        *internal |= is_internal(symbol);
    }
    for symbol in symbols.iter_mut().filter(|symbol| is_function(symbol)) {
        let Some((declared, internal)) = together.get(&key(symbol)) else {
            continue;
        };
        if !declared {
            symbol.metadata.remove(META_C_DECLARATION);
        }
        if *internal {
            symbol
                .metadata
                .insert(META_C_INTERNAL.to_string(), "true".to_string());
        }
    }
}

/// Whether the node gives a function no body: a prototype, `= 0` or `= delete`.
/// `= default` is a definition. A variable that holds a function, as
/// `int (*call)(int);` or a lambda, is no declaration of a function.
fn declares_only(node: Node, declarator: Node) -> bool {
    if node.kind() == "function_definition" {
        let mut cursor = node.walk();
        return node.child_by_field_name("body").is_none()
            && !node
                .children(&mut cursor)
                .any(|child| child.kind() == "default_method_clause");
    }
    declarator.kind() != "init_declarator" && !is_function_pointer(declarator)
}

fn inner_declarator(node: Node) -> Option<Node> {
    if let Some(inner) = node.child_by_field_name("declarator") {
        return Some(inner);
    }
    if !matches!(
        node.kind(),
        "parenthesized_declarator" | "reference_declarator" | "attributed_declarator"
    ) {
        return None;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor).last()
}

/// Whether the parentheses nearest to the name hold a pointer: `(*call)(int)`,
/// and not `(add)(int)`, nor the function `int (*get(void))(int);`.
fn is_function_pointer(declarator: Node) -> bool {
    let mut nearest = None;
    let mut next = Some(declarator);
    while let Some(node) = next {
        if node.kind() == "function_declarator" {
            nearest = Some(node);
        }
        next = inner_declarator(node);
    }
    nearest
        .and_then(|function| function.child_by_field_name("declarator"))
        .filter(|inner| inner.kind() == "parenthesized_declarator")
        .and_then(inner_declarator)
        .is_some_and(|held| held.kind() == "pointer_declarator")
}

/// `static` outside a class, or in an unnamed namespace.
fn has_internal_linkage(node: Node, above: &[Node], content: &str) -> bool {
    if above.iter().any(|outer| {
        outer.kind() == "namespace_definition" && outer.child_by_field_name("name").is_none()
    }) {
        return true;
    }
    if above.iter().any(|outer| {
        matches!(
            outer.kind(),
            "class_specifier" | "struct_specifier" | "union_specifier"
        )
    }) {
        return false;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| {
        child.kind() == "storage_class_specifier" && node_text(child, content) == "static"
    })
}

/// The named namespaces and types around a function, as `ns.Outer`, without the
/// nearest type: the qualified name has that one.
fn outer_scope(node: Node, above: &[Node], walk: Walk) -> Option<String> {
    let mut names = Vec::new();
    let mut nearest_type = None;
    for outer in above {
        let is_type = matches!(
            outer.kind(),
            "class_specifier" | "struct_specifier" | "union_specifier"
        );
        if !is_type && outer.kind() != "namespace_definition" {
            continue;
        }
        let Some(name) = outer.child_by_field_name("name") else {
            continue;
        };
        let name: String = node_text(name, walk.content)
            .replace("::", ".")
            .split_whitespace()
            .collect();
        if name.is_empty() {
            continue;
        }
        if is_type {
            nearest_type = Some(names.len());
        }
        names.push(name);
    }
    if let Some(nearest) = nearest_type {
        names.remove(nearest);
    }
    if names.is_empty() {
        let is_lost = walk.lost_from.is_some_and(|from| node.start_byte() > from);
        return is_lost.then(|| UNKNOWN_SCOPE.to_string());
    }
    Some(names.join("."))
}

/// `above` holds the nodes above `node`, the root first.
fn collect_cpp_symbols<'t>(
    node: Node<'t>,
    above: &mut Vec<Node<'t>>,
    walk: Walk,
    symbols: &mut Vec<Symbol>,
) {
    let content = walk.content;
    match node.kind() {
        "function_definition" => {
            push_function_like(
                node, above, walk, symbols, /*prefer_method_if_type*/ true,
            );
        }
        // In-class method prototypes (no body) are declaration / field_declaration,
        // not function_definition — see tree-sitter-cpp grammar dump.
        "declaration" | "field_declaration" => {
            if let Some(decl) = node.child_by_field_name("declarator")
                && is_function_like_declarator(decl)
            {
                push_function_like(
                    node, above, walk, symbols, /*prefer_method_if_type*/ true,
                );
            }
        }
        "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = node_text(name_node, content);
                if !name.is_empty() {
                    let kind = match node.kind() {
                        "class_specifier" => SymbolKind::Class,
                        "struct_specifier" => SymbolKind::Struct,
                        "union_specifier" => SymbolKind::Type,
                        "enum_specifier" => SymbolKind::Enum,
                        _ => SymbolKind::Type,
                    };
                    symbols.push(Symbol {
                        name: name.clone(),
                        kind,
                        is_public: is_public_name(&name),
                        cognitive_complexity: None,
                        cyclomatic_complexity: None,
                        line_start: Some(node.start_position().row as i32 + 1),
                        line_end: Some(node.end_position().row as i32 + 1),
                        qualified_name: None,
                        byte_start: Some(node.start_byte() as i32),
                        byte_end: Some(node.end_byte() as i32),
                        entrypoint_kind: None,
                        metadata: std::collections::BTreeMap::new(),
                    });
                }
            }
            // Continue into body for methods — fall through to children walk below.
        }
        "type_definition" => {
            // typedef — also no `name` field; reuse declarator helper (0165-D).
            if !is_nested_in_function_scope(node, above)
                && let Some(decl) = node.child_by_field_name("declarator")
                && let Some(name) = cpp_declarator_name(decl, content)
            {
                symbols.push(Symbol {
                    name: name.clone(),
                    kind: SymbolKind::Type,
                    is_public: is_public_name(&name),
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start: Some(node.start_position().row as i32 + 1),
                    line_end: Some(node.end_position().row as i32 + 1),
                    qualified_name: None,
                    byte_start: Some(node.start_byte() as i32),
                    byte_end: Some(node.end_byte() as i32),
                    entrypoint_kind: None,
                    metadata: std::collections::BTreeMap::new(),
                });
            }
        }
        "namespace_definition" => {
            // No SymbolKind::Namespace — map named namespaces to Module (spec §7.2).
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = node_text(name_node, content);
                if !name.is_empty() {
                    symbols.push(Symbol {
                        name: name.clone(),
                        kind: SymbolKind::Module,
                        is_public: is_public_name(&name),
                        cognitive_complexity: None,
                        cyclomatic_complexity: None,
                        line_start: Some(node.start_position().row as i32 + 1),
                        line_end: Some(node.end_position().row as i32 + 1),
                        qualified_name: None,
                        byte_start: Some(node.start_byte() as i32),
                        byte_end: Some(node.end_byte() as i32),
                        entrypoint_kind: None,
                        metadata: std::collections::BTreeMap::new(),
                    });
                }
            }
        }
        _ => {}
    }

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_cpp_symbols(child, above, walk, symbols);
    }
    above.pop();
}

fn push_function_like(
    node: Node,
    above: &[Node],
    walk: Walk,
    symbols: &mut Vec<Symbol>,
    prefer_method_if_type: bool,
) {
    let content = walk.content;
    let Some(decl) = node.child_by_field_name("declarator") else {
        return;
    };
    let Some(name) = cpp_declarator_name(decl, content) else {
        return;
    };

    let type_enclosing = enclosing_type_name(node, above, content);
    let is_method =
        (prefer_method_if_type && type_enclosing.is_some()) || is_qualified_declarator(decl);
    let kind = if is_method {
        SymbolKind::Method
    } else {
        SymbolKind::Function
    };
    let qualified_name = type_enclosing
        .as_ref()
        .map(|t| format!("{t}.{name}"))
        .or_else(|| {
            if is_qualified_declarator(decl) {
                Some(qualified_display(decl, content, &name))
            } else {
                None
            }
        });

    let mut metadata = std::collections::BTreeMap::new();
    if declares_only(node, decl) {
        metadata.insert(META_C_DECLARATION.to_string(), "true".to_string());
    } else if is_qualified_declarator(decl) {
        metadata.insert(META_C_OUTSIDE.to_string(), "true".to_string());
    }
    if has_internal_linkage(node, above, content) {
        metadata.insert(META_C_INTERNAL.to_string(), "true".to_string());
    }
    if let Some(scope) = outer_scope(node, above, walk) {
        metadata.insert(META_C_SCOPE.to_string(), scope);
    }

    symbols.push(Symbol {
        name: name.clone(),
        kind,
        is_public: is_public_name(&name),
        cognitive_complexity: None,
        cyclomatic_complexity: None,
        line_start: Some(node.start_position().row as i32 + 1),
        line_end: Some(node.end_position().row as i32 + 1),
        qualified_name,
        byte_start: Some(node.start_byte() as i32),
        byte_end: Some(node.end_byte() as i32),
        entrypoint_kind: None,
        metadata,
    });
}

/// True when a declaration's declarator is a function / method / operator (not a data field).
fn is_function_like_declarator(node: Node) -> bool {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind(),
            "function_declarator"
                | "function_field_declarator"
                | "abstract_function_declarator"
                | "operator_cast"
                | "destructor_name"
                | "operator_name"
        ) {
            return true;
        }
        // Stop descending into parameter lists to avoid false positives.
        if matches!(n.kind(), "parameter_list" | "argument_list") {
            continue;
        }
        let mut cursor = n.walk();
        for child in n.children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

/// The `A::name` that a declarator gives as the name of its function. One in a
/// parameter, as `std::string`, is no part of the name. Nor is a macro:
/// `void API run(void)` is read as `API::run` with the `::` missing.
fn qualified_name_node(declarator: Node) -> Option<Node> {
    let mut next = Some(declarator);
    while let Some(node) = next {
        if node.kind() == "qualified_identifier" {
            return (!node.has_error()).then_some(node);
        }
        next = inner_declarator(node);
    }
    None
}

fn is_qualified_declarator(node: Node) -> bool {
    qualified_name_node(node).is_some()
}

fn qualified_display(decl: Node, content: &str, leaf: &str) -> String {
    // Prefer Class.method style from qualified_identifier text.
    let collapsed: String = qualified_name_node(decl)
        .map(|name| node_text(name, content).replace("::", "."))
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    if collapsed.is_empty() {
        leaf.to_string()
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::symbols::SymbolKind;

    const FIXTURE: &str = r#"
#include "module.hpp"
#include <vector>

typedef int Count;

namespace demo {
class Widget {
public:
    Widget();
    ~Widget();
    int value() const;
    Widget& operator+=(int n);
    operator bool() const;
private:
    int x_;
};

struct Point {
    int x;
    int y;
};

enum Color { Red, Green, Blue };

union Pack {
    int i;
    float f;
};

int add(int a, int b) {
    return a + b;
}

void use_add() {
    (void)add(1, 2);
}
}  // namespace demo
"#;

    #[test]
    fn a_function_knows_what_is_around_it() {
        let source = "int plain();\nnamespace a::b {\nint inner();\nnamespace c {\n\
            struct Outer {\n  struct In { int run(); };\n  int go();\n};\n}\n}\n\
            namespace {\nint hidden();\n}\nint a::b::late() { return 1; }\n";
        let symbols = extract_symbols(source).unwrap().unwrap();
        for (name, expected) in [
            ("plain", None),
            ("inner", Some("a.b")),
            ("run", Some("a.b.c.Outer")),
            ("go", Some("a.b.c")),
            ("hidden", None),
            ("late", None),
        ] {
            let found = symbols.iter().find(|s| s.name == name).unwrap();
            let scope = found.metadata.get(META_C_SCOPE).map(String::as_str);
            assert_eq!(scope, expected, "{name}");
        }
        // The two branches of the `#if` open two braces, and one closes.
        let unread = "namespace a {\nint one() {\n#if X\n  if (b) {\n#else\n  if (c) {\n\
            #endif\n  }\n  return 1;\n}\n}\nint two() { return 2; }\n";
        let symbols = extract_symbols(unread).unwrap().unwrap();
        let two = symbols.iter().find(|s| s.name == "two").unwrap();
        let scope = two.metadata.get(META_C_SCOPE).map(String::as_str);
        assert_eq!(scope, Some(UNKNOWN_SCOPE), "{symbols:?}");
        // Controls: without a namespace nothing is lost, nor before the `#if`.
        let plain = unread.replace("namespace a {", "struct a {");
        for (text, name) in [(plain.as_str(), "two"), (unread, "first")] {
            let text = format!("int first() {{ return 0; }}\n{text}");
            let symbols = extract_symbols(&text).unwrap().unwrap();
            let found = symbols.iter().find(|s| s.name == name).unwrap();
            assert_eq!(found.metadata.get(META_C_SCOPE), None, "{symbols:?}");
        }
    }

    #[test]
    fn the_overload_with_a_body_is_the_row_that_is_kept() {
        let source = "class Lock {\npublic:\n  Lock(int *mu) { mu_ = mu; }\n  \
                      Lock(const Lock &) = delete;\n};\n\
                      int size(int a) { return a; }\nint size(long a);\n";
        let symbols = extract_symbols(source).unwrap().unwrap();
        // The index keeps the last row of a name.
        for (name, kind, line) in [
            ("Lock", SymbolKind::Method, 3),
            ("size", SymbolKind::Function, 6),
        ] {
            let kept = symbols.iter().rfind(|s| s.name == name && s.kind == kind);
            assert_eq!(kept.unwrap().line_start, Some(line), "{symbols:?}");
            assert!(!is_declaration(kept.unwrap()), "{symbols:?}");
        }
    }

    #[test]
    fn functions_of_two_namespaces_share_no_marks() {
        let hidden = "namespace {\nint parse() { return 0; }\n}\n";
        let open = "namespace util {\nint parse() { return 1; }\n}\n";
        for source in [format!("{hidden}{open}"), format!("{open}{hidden}")] {
            let symbols = extract_symbols(&source).unwrap().unwrap();
            // The index keeps the last row of a name.
            let kept = symbols.iter().rfind(|s| s.name == "parse").unwrap();
            assert!(!is_internal(kept), "{symbols:?}");
            let scope = kept.metadata.get(META_C_SCOPE).map(String::as_str);
            assert_eq!(scope, Some("util"), "{symbols:?}");
        }
    }

    #[test]
    fn marks_declarations_and_internal_linkage() {
        let source = r#"
int proto(int a);
extern int outside(void);
static int forward(void);
int forward(void) { return 0; }
static int lonely(void);
static int helper(void) { return 1; }
int plain(void) { return 2; }
int (*pointer)(int);
int (wrapped)(int a);
int (*getter(void))(int);
namespace {
int hidden() { return 3; }
}
class K {
public:
    void method();
    void inline_method() {}
    static int shared();
    virtual void pure() = 0;
    K() = default;
    void gone() = delete;
};
"#;
        let symbols = extract_symbols(source).unwrap().unwrap();
        let marks = |name: &str| {
            let found: Vec<_> = symbols
                .iter()
                .filter(|s| {
                    s.name == name && matches!(s.kind, SymbolKind::Function | SymbolKind::Method)
                })
                .map(|s| {
                    (
                        s.metadata.contains_key(META_C_DECLARATION),
                        s.metadata.contains_key(META_C_INTERNAL),
                    )
                })
                .collect();
            assert!(!found.is_empty(), "no {name}; {symbols:?}");
            assert!(found.iter().all(|m| *m == found[0]), "{name}: {found:?}");
            found[0]
        };
        // (declaration, internal)
        for (name, expected) in [
            ("proto", (true, false)),
            ("outside", (true, false)),
            ("forward", (false, true)),
            ("lonely", (true, true)),
            ("helper", (false, true)),
            ("plain", (false, false)),
            ("pointer", (false, false)),
            ("wrapped", (true, false)),
            ("getter", (true, false)),
            ("hidden", (false, true)),
            ("method", (true, false)),
            ("inline_method", (false, false)),
            ("shared", (true, false)),
            ("pure", (true, false)),
            ("K", (false, false)),
            ("gone", (true, false)),
        ] {
            assert_eq!(marks(name), expected, "{name}");
        }
    }

    #[test]
    fn a_type_of_a_parameter_is_no_part_of_the_name() {
        let source = "void log(const std::string& text) {}\n\
            std::string* join(std::string a) { return nullptr; }\n\
            std::string& Widget::name(std::string a) { return a_; }\n\
            Widget::operator bool() const { return true; }\n\
            void API run(void) { }\n";
        let symbols = extract_symbols(source).unwrap().unwrap();
        let found: Vec<_> = symbols
            .iter()
            .map(|s| {
                (
                    s.name.as_str(),
                    s.kind.as_str(),
                    s.qualified_name.as_deref(),
                )
            })
            .collect();
        assert!(found.contains(&("log", "Function", None)), "{found:?}");
        assert!(found.contains(&("join", "Function", None)), "{found:?}");
        assert!(found.contains(&("run", "Function", None)), "{found:?}");
        assert!(
            found.contains(&("name", "Method", Some("Widget.name"))),
            "{found:?}"
        );
        assert!(
            symbols.iter().any(|s| s.name.starts_with("operator bool")
                && s.kind == SymbolKind::Method
                && s.qualified_name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("Widget."))),
            "{found:?}"
        );
    }

    #[test]
    fn extracts_free_function_non_anonymous() {
        let symbols = extract_symbols(FIXTURE).unwrap().unwrap();
        let add = symbols
            .iter()
            .find(|s| s.name == "add" && s.kind == SymbolKind::Function)
            .expect("add free function");
        assert!(add.is_public);
        assert!(add.line_start.is_some());
    }

    #[test]
    fn extracts_class_struct_enum_union() {
        let symbols = extract_symbols(FIXTURE).unwrap().unwrap();
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Widget" && s.kind == SymbolKind::Class)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Point" && s.kind == SymbolKind::Struct)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Color" && s.kind == SymbolKind::Enum)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Pack" && s.kind == SymbolKind::Type)
        );
    }

    #[test]
    fn extracts_typedef_via_declarator_helper() {
        let symbols = extract_symbols(FIXTURE).unwrap().unwrap();
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Count" && s.kind == SymbolKind::Type),
            "typedef Count; got {:?}",
            symbols
                .iter()
                .map(|s| (&s.name, s.kind.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn extracts_methods_ctor_dtor_operator() {
        let symbols = extract_symbols(FIXTURE).unwrap().unwrap();
        // Methods inside class body
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "value" && s.kind == SymbolKind::Method),
            "value method; symbols={:?}",
            symbols
                .iter()
                .filter(|s| s.kind == SymbolKind::Method)
                .map(|s| &s.name)
                .collect::<Vec<_>>()
        );
        // ctor shares class name
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Widget" && s.kind == SymbolKind::Method),
            "ctor Widget method"
        );
        // dtor
        assert!(
            symbols
                .iter()
                .any(|s| s.name.starts_with('~') && s.kind == SymbolKind::Method),
            "destructor; got {:?}",
            symbols.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
        // operator
        assert!(
            symbols.iter().any(|s| {
                s.kind == SymbolKind::Method
                    && (s.name.contains("operator") || s.name.starts_with("operator"))
            }),
            "operator method; got {:?}",
            symbols
                .iter()
                .filter(|s| s.kind == SymbolKind::Method)
                .map(|s| &s.name)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn namespace_mapped_to_module() {
        let symbols = extract_symbols(FIXTURE).unwrap().unwrap();
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "demo" && s.kind == SymbolKind::Module)
        );
    }

    #[test]
    fn symbols_are_deterministically_sorted() {
        let a = extract_symbols(FIXTURE).unwrap().unwrap();
        let b = extract_symbols(FIXTURE).unwrap().unwrap();
        let names_a: Vec<_> = a
            .iter()
            .map(|s| (s.name.clone(), s.kind.as_str().to_string()))
            .collect();
        let names_b: Vec<_> = b
            .iter()
            .map(|s| (s.name.clone(), s.kind.as_str().to_string()))
            .collect();
        assert_eq!(names_a, names_b);
        // Sorted by name then kind
        for w in names_a.windows(2) {
            assert!(
                w[0].0 < w[1].0 || (w[0].0 == w[1].0 && w[0].1 <= w[1].1),
                "not sorted: {:?} then {:?}",
                w[0],
                w[1]
            );
        }
    }

    #[test]
    fn no_anonymous_named_functions() {
        let symbols = extract_symbols(FIXTURE).unwrap().unwrap();
        for s in symbols
            .iter()
            .filter(|s| matches!(s.kind, SymbolKind::Function | SymbolKind::Method))
        {
            assert_ne!(s.name, "anonymous", "unexpected anonymous: {s:?}");
            assert!(!s.name.is_empty());
        }
    }
}
