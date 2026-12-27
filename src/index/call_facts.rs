//! What a Python or script file says about where its plain calls can lead
//! (0799). Stored as rows of `file_bindings`: a name of such a row starts with
//! `#`, which no call does, so the rows never read as imports.
//!
//! The imports themselves are the ordinary bindings. These rows add the other
//! ways a name gets into a file, such as `const { a } = require(..)`, which
//! leave the lookup by name in place.

use crate::index::bindings::FileBinding;
use crate::index::languages::typescript::select_ts_language;
use miette::{IntoDiagnostic, Result};
use std::collections::BTreeSet;
use std::path::Path;
use tree_sitter::{Language, Node, Parser};

/// The file was read for these rows. One without it, such as a file of an older
/// index, keeps the lookup by name.
pub(crate) const FILE_READ: &str = "#read";
/// A script with an import, an export or a `require`. Without one it can share
/// its functions with other scripts through the page that loads them.
pub(crate) const SCRIPT_MODULE: &str = "#module";
/// A Python file that writes into `globals()`, as open as with a star import.
pub(crate) const OPEN_NAMES: &str = "#open";
/// Before a name that the file gives itself by an assignment or a re-export.
pub(crate) const BROUGHT_IN: &str = "#name:";

#[derive(Default)]
struct Read<'c> {
    /// Names called by themselves; only these need a row.
    called: BTreeSet<&'c str>,
    brought: BTreeSet<&'c str>,
    module: bool,
    open: bool,
}

/// Add the rows of `content` to `bindings`. Other languages get none.
pub(crate) fn add_call_facts(
    path: &Path,
    content: &str,
    bindings: &mut Vec<FileBinding>,
) -> Result<()> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let python = extension == "py";
    let language: Language = match extension {
        "py" => tree_sitter_python::LANGUAGE.into(),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            select_ts_language(Some(path))
        }
        _ => return Ok(()),
    };
    let mut parser = Parser::new();
    parser.set_language(&language).into_diagnostic()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let mut read = Read::default();
    let mut cursor = tree.walk();
    // Without recursion: a generated file can nest deeper than the stack. With
    // each node, whether it is inside a function.
    let mut nodes = vec![(tree.root_node(), false)];
    while let Some((node, inside)) = nodes.pop() {
        if python {
            read_python(node, inside, content, &mut read);
        } else {
            read_script(node, content, &mut read);
        }
        let inside = inside || matches!(node.kind(), "function_definition" | "lambda");
        nodes.extend(node.children(&mut cursor).map(|child| (child, inside)));
    }

    let row = |bound_name: String| FileBinding {
        bound_name,
        source_path: String::new(),
        binding_kind: "call_fact".to_string(),
        is_enumerable: false,
        is_local: false,
    };
    bindings.push(row(FILE_READ.to_string()));
    if read.module {
        bindings.push(row(SCRIPT_MODULE.to_string()));
    }
    if read.open {
        bindings.push(row(OPEN_NAMES.to_string()));
    }
    bindings.extend(
        read.brought
            .intersection(&read.called)
            .map(|name| row(format!("{BROUGHT_IN}{name}"))),
    );
    Ok(())
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

/// `inside` a function an assignment names a local, whose calls are never
/// linked and which no other function sees, unless it is `global`.
fn read_python<'c>(node: Node, inside: bool, content: &'c str, read: &mut Read<'c>) {
    match node.kind() {
        "call" => {
            let Some(function) = node.child_by_field_name("function") else {
                return;
            };
            if function.kind() != "identifier" {
                return;
            }
            let name = text(function, content);
            read.called.insert(name);
            read.open |= name == "globals" && writes_into(node, content);
        }
        "assignment" if !inside => {
            if let Some(left) = node.child_by_field_name("left") {
                if left.kind() == "identifier" {
                    let name = text(left, content);
                    if node
                        .child_by_field_name("right")
                        .is_none_or(|value| python_hands_over(name, value, content))
                    {
                        read.brought.insert(name);
                    }
                } else {
                    target_names(left, content, &mut read.brought);
                }
            }
        }
        "named_expression" if !inside => {
            if let Some(name) = node.child_by_field_name("name") {
                target_names(name, content, &mut read.brought);
            }
        }
        "global_statement" => target_names(node, content, &mut read.brought),
        _ => {}
    }
}

/// `globals()[..] = ..` and `globals().update(..)`.
fn writes_into(call: Node, content: &str) -> bool {
    let Some(parent) = call.parent() else {
        return false;
    };
    match parent.kind() {
        "attribute" => parent
            .child_by_field_name("attribute")
            .is_some_and(|name| text(name, content) == "update"),
        "subscript" => parent.parent().is_some_and(|above| {
            above.kind() == "assignment" && above.child_by_field_name("left") == Some(parent)
        }),
        _ => false,
    }
}

/// Whether `name = value` can make `name` a function of that name from
/// elsewhere: not so for a literal, or for another name such as `F = a.Other`.
fn python_hands_over(name: &str, value: Node, content: &str) -> bool {
    match value.kind() {
        "lambda"
        | "integer"
        | "float"
        | "string"
        | "concatenated_string"
        | "none"
        | "true"
        | "false"
        | "list"
        | "dictionary"
        | "set" => false,
        "identifier" => text(value, content) == name,
        "attribute" => {
            value
                .child_by_field_name("object")
                .is_some_and(|object| object.kind() == "call")
                || value
                    .child_by_field_name("attribute")
                    .is_some_and(|last| text(last, content) == name)
        }
        _ => true,
    }
}

/// The names that a Python target binds; `a.name` and `a[name]` do not.
fn target_names<'c>(node: Node, content: &'c str, names: &mut BTreeSet<&'c str>) {
    match node.kind() {
        "identifier" => {
            names.insert(text(node, content));
        }
        "attribute" | "subscript" => {}
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                target_names(child, content, names);
            }
        }
    }
}

fn read_script<'c>(node: Node, content: &'c str, read: &mut Read<'c>) {
    match node.kind() {
        "import_statement" => {
            read.module = true;
            // TypeScript's `import a = require('./a')` has no import clause.
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "import_require_clause"
                    && let Some(name) = child.named_child(0)
                {
                    pattern_names(name, content, &mut read.brought);
                }
            }
        }
        "export_statement" => {
            read.module = true;
            if node.child_by_field_name("source").is_some() {
                re_exported(node, content, &mut read.brought);
            }
        }
        "call_expression" => {
            let Some(function) = node.child_by_field_name("function") else {
                return;
            };
            match function.kind() {
                "identifier" => {
                    let name = text(function, content);
                    read.module |= name == "require";
                    read.called.insert(name);
                }
                "import" => read.module = true,
                _ => {}
            }
        }
        "new_expression" => {
            if let Some(constructor) = node.child_by_field_name("constructor")
                && constructor.kind() == "identifier"
            {
                read.called.insert(text(constructor, content));
            }
        }
        "variable_declarator" => {
            let Some(name) = node.child_by_field_name("name") else {
                return;
            };
            match node.child_by_field_name("value") {
                Some(value) => assigned(name, value, content, read),
                // `declare const load: () => void` is given by another script.
                None if node
                    .parent()
                    .and_then(|list| list.parent())
                    .is_some_and(|above| above.kind() == "ambient_declaration") =>
                {
                    pattern_names(name, content, &mut read.brought);
                }
                None => {}
            }
        }
        "assignment_expression" => {
            let (Some(left), Some(right)) = (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            ) else {
                return;
            };
            let target = text(left, content);
            read.module |= target.starts_with("module.exports")
                || target.starts_with("exports.")
                || target.starts_with("exports[");
            assigned(left, right, content, read);
        }
        "ambient_declaration" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "function_signature"
                    && let Some(name) = child.child_by_field_name("name")
                {
                    read.brought.insert(text(name, content));
                }
            }
        }
        _ => {}
    }
}

/// The names of `export { a, b as c } from '..'`.
fn re_exported<'c>(node: Node, content: &'c str, names: &mut BTreeSet<&'c str>) {
    let mut cursor = node.walk();
    for clause in node.named_children(&mut cursor) {
        if clause.kind() != "export_clause" {
            continue;
        }
        let mut cursor = clause.walk();
        for specifier in clause.named_children(&mut cursor) {
            for field in ["name", "alias"] {
                if let Some(name) = specifier.child_by_field_name(field) {
                    names.insert(text(name, content));
                }
            }
        }
    }
}

/// `target = value`, declared or not.
fn assigned<'c>(target: Node, value: Node, content: &'c str, read: &mut Read<'c>) {
    match target.kind() {
        "identifier" => {
            let name = text(target, content);
            if script_hands_over(name, value, content) {
                read.brought.insert(name);
            }
        }
        // `const { a } = _types`, whatever `_types` is.
        "object_pattern" | "array_pattern" => pattern_names(target, content, &mut read.brought),
        _ => {}
    }
}

/// Whether `name = value` can make `name` a function of that name from
/// elsewhere. A function written here is the file's own, and `a = b.other` is
/// no `a`; `.default` is how compiled code takes a module's function.
fn script_hands_over(name: &str, mut value: Node, content: &str) -> bool {
    while matches!(
        value.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
            | "await_expression"
    ) {
        let Some(inner) = value.named_child(0) else {
            break;
        };
        value = inner;
    }
    match value.kind() {
        "arrow_function"
        | "function_expression"
        | "generator_function"
        | "class"
        | "number"
        | "string"
        | "template_string"
        | "regex"
        | "null"
        | "undefined"
        | "true"
        | "false"
        | "object"
        | "array" => false,
        "identifier" => text(value, content) == name,
        "member_expression" => {
            value
                .child_by_field_name("object")
                .is_some_and(|object| object.kind() == "call_expression")
                || value.child_by_field_name("property").is_some_and(|last| {
                    let last = text(last, content);
                    last == name || last == "default"
                })
        }
        _ => true,
    }
}

/// The names that a script pattern binds.
fn pattern_names<'c>(node: Node, content: &'c str, names: &mut BTreeSet<&'c str>) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            names.insert(text(node, content));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of the rows of `content`, sorted.
    fn facts(file: &str, content: &str) -> Vec<String> {
        let mut rows = Vec::new();
        add_call_facts(Path::new(file), content, &mut rows).unwrap();
        let mut names: Vec<String> = rows.into_iter().map(|row| row.bound_name).collect();
        names.sort();
        names
    }

    #[test]
    fn only_the_names_that_are_called_get_a_row() {
        assert_eq!(
            facts("a.js", "const { a, b: c } = x;\na();\nnew c();\n"),
            ["#name:a", "#name:c", "#read"]
        );
        assert_eq!(
            facts(
                "a.py",
                "f = m.f\ng = m.other\ndef run():\n    h = m.h\nf()\ng()\nh()\n"
            ),
            ["#name:f", "#read"]
        );
        assert_eq!(facts("a.py", "globals().update(x)\n"), ["#open", "#read"]);
        assert_eq!(facts("a.js", "exports.a = 1;\n"), ["#module", "#read"]);
        assert_eq!(facts("a.js", "function f() {}\n"), ["#read"]);
        assert!(facts("a.rs", "fn f() {}\n").is_empty());
    }
}
