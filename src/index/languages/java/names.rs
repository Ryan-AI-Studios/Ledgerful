//! The names in scope at a Java call (0870): which variable a name in front of
//! a call is, and what type is written for it.

use super::common::{field_text, is_type_kind, node_text};
use super::facts::{JavaTarget, type_parameters, written_type};
use std::collections::HashMap;
use tree_sitter::Node;

/// What a name is at one place of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Variable {
    /// A variable whose type is written.
    Typed(String),
    /// A variable, or maybe one, of a type that is not known.
    Unknown,
    /// No variable of a method.
    NotOne,
}

/// A name that a statement declares.
struct Declared {
    name: String,
    at: usize,
    /// Empty when nothing says the type.
    written: String,
    /// A local class, record, interface or enum.
    is_type: bool,
}

/// What was read of a file, for the other calls of it.
pub(super) struct Scopes<'c> {
    content: &'c str,
    /// The declarations that stand directly in a block, by the id of its node.
    blocks: HashMap<usize, Vec<Declared>>,
    /// The pattern bindings of a method, by the id of its node.
    patterns: HashMap<usize, Vec<(String, usize)>>,
}

impl<'c> Scopes<'c> {
    pub(super) fn new(content: &'c str) -> Self {
        Self {
            content,
            blocks: HashMap::new(),
            patterns: HashMap::new(),
        }
    }

    /// What stands in front of the `method_invocation` `call`. `above` holds
    /// the nodes above it, the root first.
    pub(super) fn receiver<'t>(&mut self, call: Node<'t>, above: &[Node<'t>]) -> JavaTarget {
        let object = call.child_by_field_name("object");
        let mut cursor = call.walk();
        let qualified_super = call
            .named_children(&mut cursor)
            .any(|c| c.kind() == "super" && object.is_some_and(|o| o.id() != c.id()));
        let Some(object) = object else {
            return JavaTarget::Plain;
        };
        if qualified_super {
            return JavaTarget::QualifiedSuper(node_text(object, self.content));
        }
        match object.kind() {
            "this" => JavaTarget::This,
            "super" => JavaTarget::Super,
            "identifier" | "field_access" => self.path(object, call, above),
            _ => JavaTarget::Unknown,
        }
    }

    /// `a`, `a.b.C`, `this.f` or `Outer.this` in front of a call.
    fn path<'t>(&mut self, object: Node<'t>, call: Node<'t>, above: &[Node<'t>]) -> JavaTarget {
        let mut names = Vec::new();
        let mut current = object;
        while current.kind() == "field_access" {
            let (Some(inner), Some(field)) = (
                current.child_by_field_name("object"),
                current.child_by_field_name("field"),
            ) else {
                return JavaTarget::Unknown;
            };
            if field.kind() == "this" {
                return match (names.is_empty(), inner.kind()) {
                    (true, "identifier" | "field_access") => {
                        JavaTarget::OuterThis(node_text(inner, self.content))
                    }
                    _ => JavaTarget::Unknown,
                };
            }
            names.push(node_text(field, self.content));
            current = inner;
        }
        match current.kind() {
            "this" if names.len() == 1 => JavaTarget::Field(names.remove(0)),
            "identifier" => {
                let first = node_text(current, self.content);
                match self.variable(&first, call, above) {
                    Variable::Typed(written) if names.is_empty() => JavaTarget::Written(written),
                    Variable::NotOne if !self.hidden_type(&first, above) => {
                        names.push(first);
                        names.reverse();
                        JavaTarget::Name(names.join("."))
                    }
                    _ => JavaTarget::Unknown,
                }
            }
            _ => JavaTarget::Unknown,
        }
    }

    /// The written type of `new X()`, as a target.
    pub(super) fn construction(&mut self, written: String, above: &[Node]) -> JavaTarget {
        let first = written.split('.').next().unwrap_or_default();
        if written.is_empty() || self.hidden_type(first, above) {
            JavaTarget::Unknown
        } else {
            JavaTarget::New(written)
        }
    }

    /// Whether `name` is a type parameter or a local type at this place: no
    /// type of the project is then meant.
    fn hidden_type(&mut self, name: &str, above: &[Node]) -> bool {
        for &parent in above.iter().rev() {
            if type_parameters(parent, self.content)
                .iter()
                .any(|p| p == name)
            {
                return true;
            }
            if matches!(
                parent.kind(),
                "block" | "constructor_body" | "switch_block_statement_group"
            ) && self
                .declared(parent)
                .iter()
                .any(|d| d.is_type && d.name == name)
            {
                return true;
            }
        }
        false
    }

    /// A variable for a declaration of the type `written`.
    fn typed(&mut self, written: String, above: &[Node]) -> Variable {
        let first = written.split('.').next().unwrap_or_default();
        if written.is_empty() || self.hidden_type(first, above) {
            Variable::Unknown
        } else {
            Variable::Typed(written)
        }
    }

    /// The variable `name` of a method around `call`; the innermost
    /// declaration wins.
    fn variable<'t>(&mut self, name: &str, call: Node<'t>, above: &[Node<'t>]) -> Variable {
        let mut child = call;
        // Behind a type body, a field of that type can hide the variable.
        let mut crossed = false;
        for (depth, &parent) in above.iter().enumerate().rev() {
            let found = self.declared_by(parent, child, name);
            if let Some(written) = found {
                return if crossed {
                    Variable::Unknown
                } else {
                    self.typed(written, &above[..=depth])
                };
            }
            if matches!(
                parent.kind(),
                "method_declaration" | "constructor_declaration"
            ) && self.bound_earlier(parent, name, call.start_byte())
            {
                return Variable::Unknown;
            }
            crossed |= is_type_kind(parent.kind());
            child = parent;
        }
        Variable::NotOne
    }

    /// The written type of `name`, when `parent` declares it for `child`; empty
    /// when nothing says the type.
    fn declared_by(&mut self, parent: Node, child: Node, name: &str) -> Option<String> {
        let content = self.content;
        let is_child = |field: &str| {
            parent
                .child_by_field_name(field)
                .is_some_and(|n| n.id() == child.id())
        };
        match parent.kind() {
            "block" | "constructor_body" => self.local(parent, name, child.start_byte()),
            "switch_block_statement_group" => self
                .local(parent, name, child.start_byte())
                .or_else(|| pattern_of_case(parent, name, content)),
            "switch_block" => {
                let mut cursor = parent.walk();
                let groups: Vec<Node> = parent
                    .named_children(&mut cursor)
                    .filter(|g| {
                        g.kind() == "switch_block_statement_group"
                            && g.start_byte() < child.start_byte()
                    })
                    .collect();
                groups
                    .into_iter()
                    .rev()
                    .find_map(|group| self.local(group, name, child.start_byte()))
            }
            "switch_rule" => pattern_of_case(parent, name, content),
            "local_variable_declaration" => declarators(parent, name, child.start_byte(), content),
            "for_statement" => {
                let mut cursor = parent.walk();
                let inits: Vec<Node> = parent
                    .children_by_field_name("init", &mut cursor)
                    .filter(|init| {
                        init.kind() == "local_variable_declaration" && init.id() != child.id()
                    })
                    .collect();
                inits
                    .into_iter()
                    .find_map(|init| declarators(init, name, usize::MAX, content))
            }
            "enhanced_for_statement" => (is_child("body")
                && field_text(parent, "name", content) == name)
                .then(|| declared_type(parent, content)),
            "catch_clause" => {
                let mut cursor = parent.walk();
                let parameter = parent
                    .named_children(&mut cursor)
                    .find(|c| c.kind() == "catch_formal_parameter")?;
                if field_text(parameter, "name", content) != name {
                    return None;
                }
                let mut cursor = parameter.walk();
                let kinds = parameter
                    .named_children(&mut cursor)
                    .find(|c| c.kind() == "catch_type");
                Some(
                    kinds
                        .filter(|k| k.named_child_count() == 1)
                        .and_then(|k| k.named_child(0))
                        .map(|t| written_type(t, content))
                        .unwrap_or_default(),
                )
            }
            "try_with_resources_statement" if is_child("body") => parent
                .child_by_field_name("resources")
                .and_then(|list| resource(list, name, usize::MAX, content)),
            "resource_specification" => resource(parent, name, child.start_byte(), content),
            "method_declaration" | "constructor_declaration" => parent
                .child_by_field_name("parameters")
                .and_then(|list| parameter(list, name, content)),
            "lambda_expression" => {
                let list = parent.child_by_field_name("parameters")?;
                match list.kind() {
                    "identifier" => (node_text(list, content) == name).then(String::new),
                    "inferred_parameters" => {
                        let mut cursor = list.walk();
                        list.named_children(&mut cursor)
                            .any(|p| node_text(p, content) == name)
                            .then(String::new)
                    }
                    _ => parameter(list, name, content),
                }
            }
            "if_statement" | "ternary_expression" if is_child("consequence") => parent
                .child_by_field_name("condition")
                .and_then(|c| binding_of_condition(c, name, content)),
            "while_statement" if is_child("body") => parent
                .child_by_field_name("condition")
                .and_then(|c| binding_of_condition(c, name, content)),
            "binary_expression" if is_child("right") && is_and(parent) => parent
                .child_by_field_name("left")
                .and_then(|c| binding_of_condition(c, name, content)),
            _ => None,
        }
    }

    fn declared(&mut self, block: Node) -> &[Declared] {
        let content = self.content;
        self.blocks
            .entry(block.id())
            .or_insert_with(|| statements(block, content))
    }

    /// The local variable `name` of `block` that is declared before `before`.
    fn local(&mut self, block: Node, name: &str, before: usize) -> Option<String> {
        self.declared(block)
            .iter()
            .rev()
            .find(|d| !d.is_type && d.at < before && d.name == name)
            .map(|d| d.written.clone())
    }

    /// Whether a pattern earlier in `method` binds `name`: such a variable can
    /// still be in scope, as after `if (!(o instanceof T x)) return;`.
    fn bound_earlier(&mut self, method: Node, name: &str, before: usize) -> bool {
        let content = self.content;
        self.patterns
            .entry(method.id())
            .or_insert_with(|| {
                let mut found = Vec::new();
                let mut stack = vec![method];
                while let Some(node) = stack.pop() {
                    found.extend(
                        pattern_binding(node, content).map(|(name, _)| (name, node.start_byte())),
                    );
                    let mut cursor = node.walk();
                    stack.extend(node.named_children(&mut cursor));
                }
                found
            })
            .iter()
            .any(|(bound, at)| bound == name && *at < before)
    }
}

/// The written type of the `type` field of `node`; empty for an array.
fn declared_type(node: Node, content: &str) -> String {
    if node.child_by_field_name("dimensions").is_some() {
        return String::new();
    }
    node.child_by_field_name("type")
        .map(|t| written_type(t, content))
        .unwrap_or_default()
}

/// The written type of a declaration, and for `var` that of its `new T()`.
fn initialized(written_at: Node, value: Option<Node>, content: &str) -> String {
    let written = declared_type(written_at, content);
    let is_var = written_at
        .child_by_field_name("type")
        .is_some_and(|t| node_text(t, content) == "var");
    if !is_var {
        return written;
    }
    value
        .filter(|v| {
            v.kind() == "object_creation_expression"
                && v.child(0).is_some_and(|first| first.kind() == "new")
        })
        .and_then(|v| v.child_by_field_name("type"))
        .map(|t| written_type(t, content))
        .unwrap_or_default()
}

/// The variables of a `local_variable_declaration`.
fn variables(declaration: Node, content: &str) -> Vec<Declared> {
    let mut cursor = declaration.walk();
    declaration
        .children_by_field_name("declarator", &mut cursor)
        .map(|declarator| {
            let array = declarator.child_by_field_name("dimensions").is_some();
            let value = declarator.child_by_field_name("value");
            Declared {
                name: field_text(declarator, "name", content),
                at: declarator.start_byte(),
                written: if array {
                    String::new()
                } else {
                    initialized(declaration, value, content)
                },
                is_type: false,
            }
        })
        .collect()
}

fn declarators(declaration: Node, name: &str, before: usize, content: &str) -> Option<String> {
    variables(declaration, content)
        .into_iter()
        .find(|d| d.at < before && d.name == name)
        .map(|d| d.written)
}

/// The locals and local types that stand directly in `block`.
fn statements(block: Node, content: &str) -> Vec<Declared> {
    let mut found = Vec::new();
    let mut cursor = block.walk();
    for child in block.named_children(&mut cursor) {
        if child.kind() == "local_variable_declaration" {
            found.extend(variables(child, content));
        } else if is_type_kind(child.kind()) {
            found.push(Declared {
                name: field_text(child, "name", content),
                at: child.start_byte(),
                written: String::new(),
                is_type: true,
            });
        }
    }
    found
}

/// The variable `name` of the resources of a `try` before `before`.
fn resource(list: Node, name: &str, before: usize, content: &str) -> Option<String> {
    let mut cursor = list.walk();
    list.named_children(&mut cursor)
        .find(|r| {
            r.kind() == "resource"
                && r.start_byte() < before
                && field_text(*r, "name", content) == name
        })
        .map(|r| initialized(r, r.child_by_field_name("value"), content))
}

/// The parameter `name` of `formal_parameters`.
fn parameter(list: Node, name: &str, content: &str) -> Option<String> {
    let mut cursor = list.walk();
    for child in list.named_children(&mut cursor) {
        match child.kind() {
            "formal_parameter" if field_text(child, "name", content) == name => {
                return Some(declared_type(child, content));
            }
            // `T... x` is an array.
            "spread_parameter" => {
                let mut inner = child.walk();
                if child
                    .named_children(&mut inner)
                    .any(|c| field_text(c, "name", content) == name)
                {
                    return Some(String::new());
                }
            }
            _ => {}
        }
    }
    None
}

/// The variable that `node` binds as a pattern, with its written type.
fn pattern_binding(node: Node, content: &str) -> Option<(String, String)> {
    match node.kind() {
        "instanceof_expression" => {
            let name = field_text(node, "name", content);
            let written = node
                .child_by_field_name("right")
                .map(|t| written_type(t, content))
                .unwrap_or_default();
            (!name.is_empty()).then_some((name, written))
        }
        "type_pattern" | "record_pattern_component" => {
            let mut cursor = node.walk();
            let parts: Vec<Node> = node.named_children(&mut cursor).collect();
            match parts.as_slice() {
                [.., written, name] if name.kind() == "identifier" => {
                    Some((node_text(*name, content), written_type(*written, content)))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_and(node: Node) -> bool {
    node.child_by_field_name("operator")
        .is_some_and(|o| o.kind() == "&&")
}

/// The pattern variable `name` that holds where `condition` is true: only
/// parentheses and `&&` are followed.
fn binding_of_condition(condition: Node, name: &str, content: &str) -> Option<String> {
    let mut stack = vec![condition];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "parenthesized_expression" | "record_pattern" | "record_pattern_body" => {
                let mut cursor = node.walk();
                stack.extend(node.named_children(&mut cursor));
            }
            "binary_expression" if is_and(node) => {
                stack.extend(node.child_by_field_name("left"));
                stack.extend(node.child_by_field_name("right"));
            }
            "instanceof_expression" => {
                stack.extend(node.child_by_field_name("left"));
                stack.extend(node.child_by_field_name("pattern"));
            }
            _ => {}
        }
        if let Some((bound, written)) = pattern_binding(node, content)
            && bound == name
        {
            return Some(written);
        }
    }
    None
}

/// The variable `name` that a `case` pattern of a switch rule or group binds.
fn pattern_of_case(node: Node, name: &str, content: &str) -> Option<String> {
    let mut cursor = node.walk();
    let mut stack: Vec<Node> = node
        .named_children(&mut cursor)
        .filter(|c| c.kind() == "switch_label")
        .collect();
    while let Some(node) = stack.pop() {
        if let Some((bound, written)) = pattern_binding(node, content)
            && bound == name
        {
            return Some(written);
        }
        if matches!(
            node.kind(),
            "switch_label" | "pattern" | "record_pattern" | "record_pattern_body"
        ) {
            let mut cursor = node.walk();
            stack.extend(node.named_children(&mut cursor));
        }
    }
    None
}
