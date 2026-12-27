//! What a Python or script file gives to a file that imports it as a module
//! (0803), as rows of `file_bindings`.
//!
//! [`GIVEN`] says that the file was read for them. A row [`GIVEN_NAME`] with a
//! name holds what that name is, one way to a line, the parts separated by a
//! tab:
//!
//! - `def <name>`: the function of this file;
//! - `from <module> <name>`: that name of another module;
//! - `mod <module>`: a module;
//! - `attr <holder> <name>`: Python's `f = m.f`;
//! - `same <name>`: another name of this file;
//! - `other`: a class or a value that is no function.
//!
//! [`GIVEN_STAR`] holds the modules of which the file passes on every name.

use crate::index::bindings::FileBinding;
use crate::index::call_facts::{loaded, string_of, taken_property, unwrapped};
use crate::index::languages::python::target_names;
use crate::index::languages::typescript::function_value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::Node;

pub(crate) const GIVEN: &str = "#out";
pub(crate) const GIVEN_NAME: &str = "#out:";
pub(crate) const GIVEN_STAR: &str = "#out:*";
/// The kind of these rows.
const KIND: &str = "given_out";

/// Name, or `*` → the lines of its row.
type Given = BTreeMap<String, BTreeSet<String>>;

fn add(given: &mut Given, name: &str, line: String) {
    given.entry(name.to_string()).or_default().insert(line);
}

/// `name` is `line` from here on, or only in one `branch` of the code.
fn bind(given: &mut Given, name: &str, line: String, branch: bool) {
    if !branch {
        given.remove(name);
    }
    add(given, name, line);
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

/// The named children without the comments between them.
fn parts(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|part| !part.is_extra())
        .collect()
}

/// The rows of a Python file, or of a script, with the tree `root`.
pub(crate) fn rows(python: bool, root: Node, content: &str) -> Vec<FileBinding> {
    let mut given = Given::new();
    if python {
        read_python(root, content, &mut given);
    } else {
        read_script(root, content, &mut given);
    }
    let row = |bound_name: String, source_path: String| FileBinding {
        bound_name,
        source_path,
        binding_kind: KIND.to_string(),
        is_enumerable: false,
        is_local: false,
    };
    let mut rows = vec![row(GIVEN.to_string(), String::new())];
    rows.extend(given.into_iter().map(|(name, lines)| {
        let lines: Vec<String> = lines.into_iter().collect();
        row(format!("{GIVEN_NAME}{name}"), lines.join("\n"))
    }));
    rows
}

/// The statements that run when the module is imported: none inside a function
/// or a class. In the order of the text, as a later one takes the name.
fn read_python(root: Node, content: &str, given: &mut Given) {
    // With each node, whether it is in a branch.
    let mut nodes = vec![(root, false)];
    while let Some((node, branch)) = nodes.pop() {
        match node.kind() {
            "function_definition" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    bind(given, name, format!("def\t{name}"), branch);
                }
            }
            "class_definition" => {
                if let Some(name) = node.child_by_field_name("name") {
                    bind(given, text(name, content), "other".to_string(), branch);
                }
            }
            "decorated_definition" => {
                let definition = node.child_by_field_name("definition");
                nodes.extend(definition.map(|definition| (definition, branch)));
            }
            "import_statement" => {
                let mut cursor = node.walk();
                for name in node.children_by_field_name("name", &mut cursor) {
                    if let Some(alias) = name.child_by_field_name("alias")
                        && let Some(module) = name.child_by_field_name("name")
                    {
                        let line = format!("mod\t{}", text(module, content));
                        bind(given, text(alias, content), line, branch);
                    } else if let Some(first) = name.named_child(0) {
                        // `import a.b` binds `a`.
                        let first = text(first, content);
                        bind(given, first, format!("mod\t{first}"), branch);
                    }
                }
            }
            "import_from_statement" => {
                let Some(module) = node.child_by_field_name("module_name") else {
                    continue;
                };
                let module = text(module, content);
                let mut cursor = node.walk();
                for name in node.children_by_field_name("name", &mut cursor) {
                    let member = name.child_by_field_name("name").unwrap_or(name);
                    let bound = name.child_by_field_name("alias").unwrap_or(member);
                    let line = format!("from\t{module}\t{}", text(member, content));
                    bind(given, text(bound, content), line, branch);
                }
                if parts(node).iter().any(|p| p.kind() == "wildcard_import") {
                    add(given, "*", module.to_string());
                }
            }
            "assignment" => python_assignment(node, content, branch, given),
            "for_statement" => {
                if let Some(left) = node.child_by_field_name("left") {
                    other_targets(left, content, given);
                }
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, true)));
            }
            "as_pattern" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    other_targets(alias, content, given);
                }
            }
            "module"
            | "block"
            | "expression_statement"
            | "finally_clause"
            | "with_statement"
            | "with_clause"
            | "with_item" => {
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, branch)));
            }
            "if_statement"
            | "elif_clause"
            | "else_clause"
            | "try_statement"
            | "except_group_clause"
            | "while_statement"
            | "match_statement"
            | "case_clause" => {
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, true)));
            }
            // Its `as name` is gone after the clause.
            "except_clause" => {
                let blocks = parts(node).into_iter().filter(|p| p.kind() == "block");
                nodes.extend(blocks.map(|block| (block, true)));
            }
            _ => {}
        }
    }
}

fn other_targets(target: Node, content: &str, given: &mut Given) {
    let mut names = Vec::new();
    target_names(target, content, &mut names);
    for name in names {
        add(given, name, "other".to_string());
    }
}

/// `name = value`, also `a = b = value` and `a, b = m.a, m.b`.
fn python_assignment(node: Node, content: &str, branch: bool, given: &mut Given) {
    let mut targets = Vec::new();
    let mut value = node;
    while value.kind() == "assignment" {
        let (Some(left), Some(right)) = (
            value.child_by_field_name("left"),
            value.child_by_field_name("right"),
        ) else {
            // `name: T` alone gives nothing.
            return;
        };
        targets.push(left);
        value = right;
    }
    for left in targets {
        if matches!(left.kind(), "pattern_list" | "tuple_pattern")
            && matches!(value.kind(), "expression_list" | "tuple")
        {
            let (names, values) = (parts(left), parts(value));
            if names.len() == values.len() {
                for (name, value) in names.into_iter().zip(values) {
                    python_value(name, value, content, branch, given);
                }
                continue;
            }
        }
        python_value(left, value, content, branch, given);
    }
}

fn python_value(target: Node, value: Node, content: &str, mut branch: bool, given: &mut Given) {
    if target.kind() != "identifier" {
        other_targets(target, content, given);
        return;
    }
    let name = text(target, content);
    // `a if x else b` is one of the two.
    let mut values = vec![value];
    while let Some(value) = values.pop() {
        let line = match value.kind() {
            "parenthesized_expression" => {
                values.extend(parts(value));
                continue;
            }
            "conditional_expression" => {
                let mut either = parts(value);
                if either.len() == 3 {
                    // The condition is in the middle.
                    either.remove(1);
                }
                values.extend(either);
                continue;
            }
            // The place of a module that is missing.
            "none" => continue,
            "identifier" if text(value, content) == name => continue,
            "identifier" => format!("same\t{}", text(value, content)),
            _ => match attribute_of(value, content) {
                Some((holder, member)) => format!("attr\t{holder}\t{member}"),
                // `f = wrap(f)` is still `f`.
                None if uses_name(value, name, content) => continue,
                None => "other".to_string(),
            },
        };
        bind(given, name, line, branch);
        // The other value is one more.
        branch = true;
    }
}

/// Whether the expression `value` uses the variable `name`.
fn uses_name(value: Node, name: &str, content: &str) -> bool {
    let mut nodes = vec![value];
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "identifier" if text(node, content) == name => return true,
            "attribute" => nodes.extend(node.child_by_field_name("object")),
            "keyword_argument" => nodes.extend(node.child_by_field_name("value")),
            _ => nodes.extend(parts(node)),
        }
    }
    false
}

/// `object.member`, when the object is a plain name.
fn attribute_of<'c>(value: Node, content: &'c str) -> Option<(&'c str, &'c str)> {
    if value.kind() != "attribute" {
        return None;
    }
    let object = value.child_by_field_name("object")?;
    let member = value.child_by_field_name("attribute")?;
    (object.kind() == "identifier").then(|| (text(object, content), text(member, content)))
}

/// What a name of a script is.
#[derive(Clone, Copy)]
enum Origin<'c> {
    /// A function that the file declares under this name.
    Function(&'c str),
    /// The value of `exports.name = function ..`.
    Exported(&'c str),
    /// Another name of the file.
    Local(&'c str),
    From(&'c str, &'c str),
    Module(&'c str),
    /// A property of a name of the file.
    Member(&'c str, &'c str),
    Other,
}

#[derive(Default)]
struct Script<'c> {
    /// What the names at the top of the file are.
    locals: HashMap<&'c str, Origin<'c>>,
    /// The names of the functions that it declares.
    functions: HashSet<&'c str>,
    /// `export ..`
    exports: Vec<(&'c str, Origin<'c>)>,
    stars: Vec<&'c str>,
    /// `exports.a = ..` and `module.exports = ..`. The last one of them counts,
    /// and each that is in a branch.
    common: Vec<(&'c str, Origin<'c>)>,
    /// `module.exports = { ...require(..) }`: a name in `common` goes before.
    common_spread: Vec<&'c str>,
    /// `module.exports = require(..)`.
    common_whole: Vec<&'c str>,
    /// `module.exports` is another object than `exports` now.
    replaced: bool,
}

impl<'c> Script<'c> {
    /// `exports.name = ..`
    fn give(&mut self, name: &'c str, origin: Origin<'c>, branch: bool) {
        if !branch {
            self.common.retain(|(other, _)| *other != name);
        }
        self.common.push((name, origin));
    }

    /// `module.exports` is something else from here on.
    fn forget(&mut self) {
        self.common.clear();
        self.common_spread.clear();
        self.common_whole.clear();
    }

    fn declare(&mut self, name: &'c str, origin: Origin<'c>) {
        if matches!(origin, Origin::Function(_)) {
            self.functions.insert(name);
        }
        self.locals.insert(name, origin);
    }
}

fn read_script<'c>(root: Node, content: &'c str, given: &mut Given) {
    let mut read = Script::default();
    // In the order of the text, without the bodies of functions and classes.
    // With each node, whether it is in a branch.
    let mut nodes = vec![(root, false)];
    while let Some((node, branch)) = nodes.pop() {
        match node.kind() {
            "program" | "statement_block" | "finally_clause" => {
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, branch)));
            }
            "if_statement" | "else_clause" | "try_statement" | "catch_clause" => {
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, true)));
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    read.declare(name, Origin::Function(name));
                }
            }
            "class_declaration" | "abstract_class_declaration" | "enum_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    read.declare(text(name, content), Origin::Other);
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                declarations(node, content, branch, &mut read);
            }
            "expression_statement" => {
                if let Some(first) = parts(node).first().copied()
                    && first.kind() == "assignment_expression"
                {
                    common_assignment(first, content, branch, &mut read);
                }
            }
            "import_statement" => imports(node, content, &mut read),
            "export_statement" => export(node, content, &mut read),
            _ => {}
        }
    }

    let line = |origin: Origin<'c>| {
        let mut origin = origin;
        // `const a = b; export { a }`: a few steps are enough.
        for _ in 0..4 {
            origin = match origin {
                Origin::Local(name) => read.locals.get(name).copied().unwrap_or(Origin::Other),
                Origin::Member(holder, member) => match read.locals.get(holder) {
                    Some(Origin::Module(module)) => Origin::From(module, member),
                    _ => Origin::Other,
                },
                _ => break,
            };
        }
        match origin {
            Origin::Function(name) => format!("def\t{name}"),
            // A declared function of the name keeps its row (0802).
            Origin::Exported(name) if !read.functions.contains(name) => format!("def\t{name}"),
            Origin::From(module, member) => format!("from\t{module}\t{member}"),
            Origin::Module(module) => format!("mod\t{module}"),
            _ => "other".to_string(),
        }
    };
    for &(name, origin) in read.exports.iter().chain(&read.common) {
        add(given, name, line(origin));
    }
    // Where one branch gives a name and another a whole module, it is either.
    let names: BTreeSet<&str> = read.common.iter().map(|(name, _)| *name).collect();
    for module in &read.common_whole {
        for name in &names {
            add(given, name, format!("from\t{module}\t{name}"));
        }
    }
    let stars = read.stars.iter().chain(&read.common_spread);
    for module in stars.chain(&read.common_whole) {
        add(given, "*", module.to_string());
    }
}

/// The value of a variable, a property or an export.
fn origin_of<'c>(value: Node, content: &'c str) -> Origin<'c> {
    if let Some(module) = loaded(value, content) {
        return Origin::Module(module);
    }
    let value = unwrapped(value);
    match value.kind() {
        "identifier" => Origin::Local(text(value, content)),
        "member_expression" => {
            let (Some(object), Some(member)) = (
                value.child_by_field_name("object"),
                value.child_by_field_name("property"),
            ) else {
                return Origin::Other;
            };
            let object = unwrapped(object);
            let member = text(member, content);
            match loaded(object, content) {
                Some(module) => Origin::From(module, member),
                None if object.kind() == "identifier" => {
                    Origin::Member(text(object, content), member)
                }
                None => Origin::Other,
            }
        }
        _ => Origin::Other,
    }
}

/// `const a = .., { b } = require(..)`
fn declarations<'c>(node: Node, content: &'c str, branch: bool, read: &mut Script<'c>) {
    for declarator in parts(node) {
        let Some(name) = declarator.child_by_field_name("name") else {
            continue;
        };
        let value = declarator.child_by_field_name("value");
        match name.kind() {
            "identifier" => {
                let name = text(name, content);
                match value {
                    // `var a = exports.a = function ..` is the function of `a`.
                    Some(mut value) if value.kind() == "assignment_expression" => {
                        common_assignment(value, content, branch, read);
                        while value.kind() == "assignment_expression"
                            && let Some(right) = value.child_by_field_name("right")
                        {
                            value = right;
                        }
                        let origin = match function_value(value) {
                            Some(_) => Origin::Function(name),
                            None => origin_of(value, content),
                        };
                        read.locals.insert(name, origin);
                    }
                    Some(value) => {
                        let origin = match function_value(value) {
                            Some(_) => Origin::Function(name),
                            None => origin_of(value, content),
                        };
                        read.declare(name, origin);
                    }
                    None => read.declare(name, Origin::Other),
                }
            }
            "object_pattern" => {
                let holder = value.map(|value| origin_of(value, content));
                for property in parts(name) {
                    let Some((member, bound)) = taken_property(property, content) else {
                        continue;
                    };
                    let origin = match holder {
                        Some(Origin::Module(module)) => Origin::From(module, member),
                        Some(Origin::Local(holder)) => Origin::Member(holder, member),
                        _ => Origin::Other,
                    };
                    read.declare(bound, origin);
                }
            }
            _ => {}
        }
    }
}

fn imports<'c>(node: Node, content: &'c str, read: &mut Script<'c>) {
    let source = node
        .child_by_field_name("source")
        .and_then(|source| string_of(source, content));
    for clause in parts(node) {
        if clause.kind() == "import_require_clause"
            && let Some(name) = clause.named_child(0)
            && let Some(source) = clause.child_by_field_name("source")
            && let Some(module) = string_of(source, content)
        {
            read.declare(text(name, content), Origin::Module(module));
        }
        let (true, Some(module)) = (clause.kind() == "import_clause", source) else {
            continue;
        };
        for part in parts(clause) {
            match part.kind() {
                "identifier" => {
                    read.declare(text(part, content), Origin::From(module, "default"));
                }
                "namespace_import" => {
                    if let Some(name) = parts(part).first().copied() {
                        read.declare(text(name, content), Origin::Module(module));
                    }
                }
                "named_imports" => {
                    for specifier in parts(part) {
                        let Some(name) = specifier.child_by_field_name("name") else {
                            continue;
                        };
                        let bound = specifier.child_by_field_name("alias").unwrap_or(name);
                        let origin = Origin::From(module, text(name, content));
                        read.declare(text(bound, content), origin);
                    }
                }
                _ => {}
            }
        }
    }
}

fn export<'c>(node: Node, content: &'c str, read: &mut Script<'c>) {
    let source = node
        .child_by_field_name("source")
        .and_then(|source| string_of(source, content));
    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    let has = |kind: &str| children.iter().any(|child| child.kind() == kind);
    // `export type { T }` gives no value. The grammar does not know
    // `export type * from`.
    if has("type") || text(node, content).split_whitespace().nth(1) == Some("type") {
        return;
    }
    let default = has("default");
    if let Some(declaration) = node.child_by_field_name("declaration") {
        match declaration.kind() {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = declaration.child_by_field_name("name") {
                    let name = text(name, content);
                    read.declare(name, Origin::Function(name));
                    let exported = if default { "default" } else { name };
                    read.exports.push((exported, Origin::Function(name)));
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                declarations(declaration, content, false, read);
                for declarator in parts(declaration) {
                    if let Some(name) = declarator.child_by_field_name("name")
                        && name.kind() == "identifier"
                    {
                        let name = text(name, content);
                        read.exports.push((name, Origin::Local(name)));
                    }
                }
            }
            // A type or an overload is no value of its own.
            "class_declaration" | "abstract_class_declaration" | "enum_declaration" => {
                if let Some(name) = declaration.child_by_field_name("name") {
                    let name = text(name, content);
                    let exported = if default { "default" } else { name };
                    read.exports.push((exported, Origin::Other));
                }
            }
            _ => {}
        }
        return;
    }
    if default {
        if let Some(value) = node.child_by_field_name("value") {
            let origin = match function_value(value) {
                // The function of the file is `default` (0802).
                Some(_) => Origin::Function("default"),
                None => origin_of(value, content),
            };
            read.exports.push(("default", origin));
        }
        return;
    }
    // `export = x`
    if has("=") {
        read.replaced = true;
        read.forget();
        return;
    }
    for child in &children {
        match child.kind() {
            "export_clause" => {
                for specifier in parts(*child) {
                    let Some(name) = specifier.child_by_field_name("name") else {
                        continue;
                    };
                    let name = text(name, content);
                    let exported = specifier
                        .child_by_field_name("alias")
                        .map_or(name, |alias| text(alias, content));
                    let origin = match source {
                        Some(module) => Origin::From(module, name),
                        None => Origin::Local(name),
                    };
                    read.exports.push((exported, origin));
                }
            }
            "namespace_export" => {
                if let Some(name) = parts(*child).first().copied() {
                    read.exports.push((text(name, content), Origin::Other));
                }
            }
            "*" => read.stars.extend(source),
            _ => {}
        }
    }
}

/// `module.exports = ..`, `module.exports.a = ..` and `exports.a = ..`, also in
/// a chain.
fn common_assignment<'c>(node: Node, content: &'c str, branch: bool, read: &mut Script<'c>) {
    let mut targets: Vec<(&'c str, Node)> = Vec::new();
    let mut value = node;
    while value.kind() == "assignment_expression" {
        let (Some(left), Some(right)) = (
            value.child_by_field_name("left"),
            value.child_by_field_name("right"),
        ) else {
            return;
        };
        targets.push((text(left, content), right));
        value = right;
    }
    if targets
        .iter()
        .any(|(target, _)| *target == "module.exports")
    {
        let inner = unwrapped(value);
        if text(inner, content) != "exports" {
            if !branch {
                read.forget();
                // `exports = module.exports = ..` keeps them one.
                read.replaced = !targets.iter().any(|(target, _)| *target == "exports");
            }
            if inner.kind() == "object" {
                object_exports(inner, content, read);
            } else {
                read.common_whole.extend(loaded(inner, content));
            }
        } else {
            read.replaced = false;
        }
    }
    for (target, right) in targets {
        let name = match target.strip_prefix("module.exports.") {
            Some(name) => name,
            None => match target.strip_prefix("exports.") {
                Some(name) if !read.replaced => name,
                _ => continue,
            },
        };
        if name.contains(['.', '[']) {
            continue;
        }
        let origin = match function_value(right) {
            Some(_) => Origin::Exported(name),
            None => origin_of(right, content),
        };
        read.give(name, origin, branch);
    }
}

/// `module.exports = { a, b: c, ...require('./d') }`
fn object_exports<'c>(object: Node, content: &'c str, read: &mut Script<'c>) {
    for property in parts(object) {
        match property.kind() {
            "shorthand_property_identifier" => {
                let name = text(property, content);
                read.common.push((name, Origin::Local(name)));
            }
            "pair" => {
                if let Some(key) = property.child_by_field_name("key")
                    && let Some(value) = property.child_by_field_name("value")
                {
                    let key = string_of(key, content).unwrap_or_else(|| text(key, content));
                    read.common.push((key, origin_of(value, content)));
                }
            }
            "method_definition" => {
                if let Some(name) = property.child_by_field_name("name") {
                    read.common.push((text(name, content), Origin::Other));
                }
            }
            "spread_element" => {
                if let Some(module) = parts(property)
                    .first()
                    .and_then(|value| loaded(*value, content))
                {
                    read.common_spread.push(module);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tree_sitter::Parser;

    /// The rows of `content` without the marker, as `name=line|line`.
    fn given(file: &str, content: &str) -> Vec<String> {
        let python = file.ends_with(".py");
        let language = if python {
            tree_sitter_python::LANGUAGE.into()
        } else {
            crate::index::languages::typescript::select_ts_language(Some(Path::new(file)))
        };
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = crate::index::syntax_tree::parse(&mut parser, content).unwrap();
        rows(python, tree.root_node(), content)
            .into_iter()
            .filter(|row| row.bound_name != GIVEN)
            .map(|row| {
                let lines = row.source_path.replace('\t', " ").replace('\n', "|");
                format!("{}={lines}", &row.bound_name[GIVEN_NAME.len()..])
            })
            .collect()
    }

    #[test]
    fn a_python_module_gives_what_its_statements_bind() {
        let content = "\
from .core import run as go, stop
from .more import *
import os.path
import a.b as c
try:
    from fast import pick
except ImportError:
    pick = None
def work():
    hidden = 1
@cached
def cached_work():
    pass
class Box:
    def lid(self):
        pass
box = Box()
work = wrap(work)
alias = work
f = c.f
";
        assert_eq!(
            given("lib.py", content),
            [
                "*=.more",
                "Box=other",
                "alias=same work",
                "box=other",
                "c=mod a.b",
                "cached_work=def cached_work",
                "f=attr c f",
                "go=from .core run",
                "os=mod os",
                "pick=from fast pick",
                "stop=from .core stop",
                "work=def work",
            ]
        );
    }

    #[test]
    fn a_script_module_gives_its_exports() {
        let content = "\
import { a } from './a';
import * as n from './n';
export function run() {}
export const two = () => 1, value = 2;
export default function main() {}
export { a, a as b, local as c };
export { d as e } from './d';
export * from './all';
export * as ns from './ns';
export function run(a: string): void;
export interface value2 {}
export type { d as shape } from './d';
export type * from './types';
function local() {}
function unexported() {}
";
        assert_eq!(
            given("m.ts", content),
            [
                "*=./all",
                "a=from ./a a",
                "b=from ./a a",
                "c=def local",
                "default=def main",
                "e=from ./d d",
                "ns=other",
                "run=def run",
                "two=def two",
                "value=other",
            ]
        );
    }

    #[test]
    fn a_common_module_gives_what_its_exports_have_at_the_end() {
        assert_eq!(
            given(
                "a.js",
                "const { x } = require('./x');\nfunction f() {}\nfunction kept() {}\n\
                 exports.early = f;\n\
                 module.exports = { f, g: f, x, h: function () {}, ...require('./y') };\n\
                 module.exports.late = () => 1;\nexports.stale = f;\n\
                 module.exports.kept = function () {};\n"
            ),
            [
                "*=./y",
                "f=def f",
                "g=def f",
                "h=other",
                "kept=other",
                "late=def late",
                "x=from ./x x",
            ]
        );
        assert_eq!(
            given(
                "a.js",
                "exports.go = function go() {};\nexports.sub = require('./s');\n\
                 var v = exports.v = function () {};\n"
            ),
            ["go=def go", "sub=mod ./s", "v=def v"]
        );
        assert!(given("a.js", "module.exports = make();\nexports.a = f;\n").is_empty());
    }

    #[test]
    fn a_later_statement_takes_the_name_and_a_branch_adds_to_it() {
        for (content, expected) in [
            // Python.
            ("def f(): pass\nfrom .b import f\n", vec!["f=from .b f"]),
            ("from .b import f\ndef f(): pass\n", vec!["f=def f"]),
            (
                "def f(): pass\nif X:\n    from .b import f\n",
                vec!["f=def f|from .b f"],
            ),
            (
                "try:\n    from .b import f\nexcept ImportError:\n    def f(): pass\n",
                vec!["f=def f|from .b f"],
            ),
            (
                "if X:\n    from .b import f\nelse:\n    from .c import f\ndef f(): pass\n",
                vec!["f=def f"],
            ),
            ("with x:\n    f = m.g\n    f = m.f\n", vec!["f=attr m f"]),
            ("f = a.f if X else b.f\n", vec!["f=attr a f|attr b f"]),
            ("f = (a.f if X else None)\n", vec!["f=attr a f"]),
            ("f = a.f if X else make()\n", vec!["f=attr a f|other"]),
            (
                "f = g if X else a.f if Y else h\n",
                vec!["f=attr a f|same g|same h"],
            ),
            ("def f(): pass\nf = 'f'\n", vec!["f=other"]),
            ("def f(): pass\nf = make(f=1)\n", vec!["f=other"]),
            ("def f(): pass\nf = make(x.f)\n", vec!["f=other"]),
            ("def f(): pass\nf = make(g=f)\n", vec!["f=def f"]),
        ] {
            assert_eq!(given("a.py", content), expected, "{content}");
        }
        for (content, expected) in [
            (
                "if (x) { module.exports = require('./a'); } else { module.exports = require('./b'); }",
                vec!["*=./a|./b"],
            ),
            (
                "module.exports = require('./a');\nif (x) module.exports = require('./b');",
                vec!["*=./a|./b"],
            ),
            (
                "if (x) module.exports = require('./a');\nmodule.exports = require('./b');",
                vec!["*=./b"],
            ),
            (
                "function f() {}\ntry { module.exports = require('./a'); } \
                 catch (e) { module.exports = { f }; }",
                vec!["*=./a", "f=def f|from ./a f"],
            ),
            (
                "module.exports = { ...require('./a') };\nmodule.exports = { ...require('./b') };",
                vec!["*=./b"],
            ),
            (
                "exports.f = void 0;\nexports.f = function () {};",
                vec!["f=def f"],
            ),
            (
                "exports.f = f;\nfunction f() {}\nexports.f = require('x');",
                vec!["f=mod x"],
            ),
            (
                "if (x) { exports.f = require('./a').f; } else { exports.f = require('./b').f; }",
                vec!["f=from ./a f|from ./b f"],
            ),
        ] {
            assert_eq!(given("a.js", content), expected, "{content}");
        }
    }
}
