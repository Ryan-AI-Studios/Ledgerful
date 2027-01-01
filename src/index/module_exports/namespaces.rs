//! The namespaces of a script whose functions another name can reach as
//! `ns.name` (0900).
//!
//! A function of a namespace has a row under its bare name, and a file has one
//! row for all functions of a name. So a function is told only where the file
//! declares one function of its name.

use super::{parts, text};
use crate::index::call_facts::{pattern_names, string_of, unwrapped};
use crate::index::languages::typescript::{exported_name, function_value};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// `namespace name {}` of the file itself.
pub(super) struct Space<'c> {
    pub(super) name: &'c str,
    pub(super) exported: bool,
    /// The functions that it exports.
    pub(super) functions: Vec<&'c str>,
}

/// What the whole file says of names.
#[derive(Default)]
struct Seen<'c> {
    /// How often a namespace of the name is written, at any depth.
    spaces: HashMap<&'c str, usize>,
    /// How many functions of the name the file declares, at any depth.
    functions: HashMap<&'c str, usize>,
    /// Names that are assigned anywhere.
    assigned: HashSet<&'c str>,
    /// `a.b = ..`, and `a[b] = ..` with `None` when the text does not say `b`.
    members: HashSet<(&'c str, Option<&'c str>)>,
}

/// The namespaces that are written once, directly in the file, and whose name
/// is no class, function, enum or variable of it. Nested ones and
/// `declare namespace` are not read.
pub(super) fn script_namespaces<'c>(root: Node, content: &'c str) -> Vec<Space<'c>> {
    let mut written = Vec::new();
    // What else the file declares directly, also with `declare`.
    let mut others: HashSet<&'c str> = HashSet::new();
    for statement in parts(root) {
        let exported = statement.kind() == "export_statement";
        let declaration = match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            "expression_statement" => parts(statement).first().copied(),
            _ => Some(statement),
        };
        let Some(declaration) = declaration else {
            continue;
        };
        if matches!(declaration.kind(), "internal_module" | "module") {
            if let Some(name) = declaration.child_by_field_name("name")
                && name.kind() == "identifier"
                && let Some(body) = declaration.child_by_field_name("body")
            {
                written.push((text(name, content), exported, body));
            }
        } else {
            declared(declaration, content, &mut others);
        }
    }
    if written.is_empty() {
        return Vec::new();
    }
    let seen = seen(root, content);
    written
        .into_iter()
        .filter(|(name, _, _)| {
            seen.spaces.get(name) == Some(&1)
                && !others.contains(name)
                && !seen.assigned.contains(name)
        })
        .map(|(name, exported, body)| Space {
            name,
            exported,
            functions: functions_of(name, body, content, &seen),
        })
        .collect()
}

/// The names that the statement `node` declares, without those of types.
fn declared<'c>(node: Node, content: &'c str, names: &mut HashSet<&'c str>) {
    let mut nodes = vec![node];
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "ambient_declaration" => nodes.extend(parts(node)),
            "lexical_declaration" | "variable_declaration" => {
                for declarator in parts(node) {
                    if let Some(name) = declarator.child_by_field_name("name") {
                        names.extend(pattern_names(name, content));
                    }
                }
            }
            "function_declaration"
            | "generator_function_declaration"
            | "function_signature"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    names.insert(text(name, content));
                }
            }
            "internal_module" | "module" | "import_alias" => {
                let name = node
                    .child_by_field_name("name")
                    .or_else(|| parts(node).first().copied());
                if let Some(name) = name {
                    names.insert(first_of(text(name, content)));
                }
            }
            _ => {}
        }
    }
}

/// `A` of `namespace A.B`.
fn first_of(name: &str) -> &str {
    name.split('.').next().unwrap_or(name).trim()
}

fn seen<'c>(root: Node, content: &'c str) -> Seen<'c> {
    let mut seen = Seen::default();
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        let name = node.child_by_field_name("name");
        match node.kind() {
            "internal_module" | "module" => {
                if let Some(name) = name {
                    *seen
                        .spaces
                        .entry(first_of(text(name, content)))
                        .or_default() += 1;
                }
            }
            "function_declaration"
            | "generator_function_declaration"
            | "function_signature"
            | "function_expression"
            | "generator_function" => {
                if let Some(name) = name {
                    *seen.functions.entry(text(name, content)).or_default() += 1;
                }
            }
            "variable_declarator" => {
                if let Some(name) = name
                    && name.kind() == "identifier"
                    && node
                        .child_by_field_name("value")
                        .and_then(function_value)
                        .is_some()
                {
                    *seen.functions.entry(text(name, content)).or_default() += 1;
                }
            }
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left") {
                    assigned(left, content, &mut seen);
                    if let Some(name) = exported_name(left, content)
                        && node
                            .child_by_field_name("right")
                            .and_then(function_value)
                            .is_some()
                    {
                        *seen.functions.entry(name).or_default() += 1;
                    }
                }
            }
            "update_expression" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    assigned(argument, content, &mut seen);
                }
            }
            // `Object.assign(ns, ..)` can replace any of its names.
            "call_expression" => {
                let called = node.child_by_field_name("function");
                let writes = called.is_some_and(|called| {
                    matches!(
                        text(called, content),
                        "Object.assign" | "Object.defineProperty" | "Object.defineProperties"
                    )
                });
                let first = node
                    .child_by_field_name("arguments")
                    .filter(|_| writes)
                    .and_then(|arguments| parts(arguments).first().copied())
                    .map(unwrapped);
                if let Some(first) = first
                    && first.kind() == "identifier"
                {
                    seen.members.insert((text(first, content), None));
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor));
    }
    seen
}

/// What an assignment to `target` changes.
fn assigned<'c>(target: Node, content: &'c str, seen: &mut Seen<'c>) {
    let target = unwrapped(target);
    let name = match target.kind() {
        "member_expression" => target
            .child_by_field_name("property")
            .map(|property| text(property, content)),
        "subscript_expression" => target
            .child_by_field_name("index")
            .and_then(|index| string_of(index, content)),
        _ => {
            seen.assigned.extend(pattern_names(target, content));
            return;
        }
    };
    if let Some(object) = target.child_by_field_name("object") {
        let object = unwrapped(object);
        if object.kind() == "identifier" {
            seen.members.insert((text(object, content), name));
        }
    }
}

/// The functions that the namespace `space` with the body `body` exports: a
/// function declaration or a `const` with a function value, whose name the
/// namespace gives once and the file has one function of.
fn functions_of<'c>(space: &'c str, body: Node, content: &'c str, seen: &Seen<'c>) -> Vec<&'c str> {
    if seen.members.contains(&(space, None)) {
        return Vec::new();
    }
    // How often the body declares each name, and its overload signatures.
    let mut given: HashMap<&'c str, usize> = HashMap::new();
    let mut signatures: HashMap<&'c str, usize> = HashMap::new();
    let mut exported = Vec::new();
    // What the body itself assigns by a plain name.
    let assigned = self::seen(body, content).assigned;
    for statement in parts(body) {
        let exports = statement.kind() == "export_statement";
        let declaration = match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            "expression_statement" => parts(statement).first().copied(),
            _ => Some(statement),
        };
        let Some(declaration) = declaration else {
            continue;
        };
        let name = declaration
            .child_by_field_name("name")
            .map(|name| text(name, content));
        if declaration.kind() == "function_signature" {
            if let Some(name) = name {
                *signatures.entry(name).or_default() += 1;
            }
            continue;
        }
        let mut names = HashSet::new();
        declared(declaration, content, &mut names);
        for name in names {
            *given.entry(name).or_default() += 1;
        }
        if !exports {
            continue;
        }
        match declaration.kind() {
            "function_declaration" | "generator_function_declaration" => exported.extend(name),
            "lexical_declaration" => {
                let mut cursor = declaration.walk();
                if !declaration
                    .children(&mut cursor)
                    .any(|child| child.kind() == "const")
                {
                    continue;
                }
                for declarator in parts(declaration) {
                    if let Some(name) = declarator.child_by_field_name("name")
                        && name.kind() == "identifier"
                        && declarator
                            .child_by_field_name("value")
                            .and_then(function_value)
                            .is_some()
                    {
                        exported.push(text(name, content));
                    }
                }
            }
            _ => {}
        }
    }
    exported.retain(|&name| {
        let functions = seen.functions.get(name).copied().unwrap_or_default();
        let overloads = signatures.get(name).copied().unwrap_or_default();
        given.get(name) == Some(&1)
            && functions == overloads + 1
            && !assigned.contains(name)
            && !seen.members.contains(&(space, Some(name)))
    });
    exported
}
