//! The names that one version of a file offers to an import of them (0821).
//!
//! Two sets, so that doubt says nothing: [`sure_names`] of the version before
//! holds only what it surely offered, [`possible_names`] of the version now all
//! that it can offer. A name is gone when the first has it and the second does
//! not. `None` means that the answer is not known.

use super::{parts, script_of, text};
use crate::index::call_facts::{pattern_names, string_of, unwrapped};
use crate::index::languages::typescript::select_ts_language;
use crate::index::resolve::{Family, file_family};
use std::collections::BTreeSet;
use std::path::Path;
use tree_sitter::{Language, Node, Parser, Tree};

/// What Python gives each module by itself.
const IMPLICIT: [&str; 11] = [
    "__annotations__",
    "__builtins__",
    "__cached__",
    "__class__",
    "__dict__",
    "__doc__",
    "__file__",
    "__loader__",
    "__name__",
    "__package__",
    "__path__",
];

/// Words of Python that can bind a name that nothing shows.
const DYNAMIC: [&str; 7] = [
    "delattr", "eval", "exec", "globals", "locals", "setattr", "vars",
];

/// Whether the names of `path` can be read: a script or a Python module, and no
/// file of declarations or stubs.
pub(crate) fn offers_names(path: &str) -> bool {
    match file_family(path) {
        Some(Family::Python) => path.ends_with(".py"),
        Some(Family::Script) => ![".d.ts", ".d.mts", ".d.cts"]
            .iter()
            .any(|end| path.ends_with(end)),
        _ => false,
    }
}

/// `None` also for a tree with a syntax error.
fn tree_of(path: &str, content: &str) -> Option<(Family, Tree)> {
    if !offers_names(path) {
        return None;
    }
    let family = file_family(path)?;
    let language: Language = if family == Family::Python {
        tree_sitter_python::LANGUAGE.into()
    } else {
        select_ts_language(Some(Path::new(path)))
    };
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content).ok()?;
    (!tree.root_node().has_error()).then_some((family, tree))
}

/// The names that the file surely offers: none under a condition.
pub(crate) fn sure_names(path: &str, content: &str) -> Option<BTreeSet<String>> {
    let (family, tree) = tree_of(path, content)?;
    Some(if family == Family::Python {
        python_sure(tree.root_node(), content)
    } else {
        script_sure(tree.root_node(), content)
    })
}

/// All the names that the file can offer. `None` when it can offer any name.
pub(crate) fn possible_names(path: &str, content: &str) -> Option<BTreeSet<String>> {
    let (family, tree) = tree_of(path, content)?;
    if family == Family::Python {
        python_possible(tree.root_node(), content)
    } else {
        script_possible(tree.root_node(), content)
    }
}

/// Every node below `root`, without recursion.
fn every_node(root: Node<'_>) -> Vec<Node<'_>> {
    let mut found = Vec::new();
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        found.push(node);
        nodes.extend(parts(node));
    }
    found
}

fn identifiers(node: Node, content: &str, names: &mut BTreeSet<String>) {
    for node in every_node(node) {
        if node.kind() == "identifier" {
            names.insert(text(node, content).to_string());
        }
    }
}

/// The names that an import statement of Python binds.
fn python_imported(node: Node, content: &str, names: &mut BTreeSet<String>) {
    let from = node.kind() == "import_from_statement";
    let mut cursor = node.walk();
    for name in node.children_by_field_name("name", &mut cursor) {
        let bound = match name.child_by_field_name("alias") {
            Some(alias) => Some(alias),
            None if from => Some(name),
            // `import a.b` binds `a`.
            None => name.named_child(0),
        };
        if let Some(bound) = bound {
            names.insert(text(bound, content).to_string());
        }
    }
}

/// What the statements at the top of the module bind, without those under a
/// condition, a loop, `try` or `with`, and without what a `del` names.
fn python_sure(root: Node, content: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for statement in parts(root) {
        let statement = match statement.kind() {
            "decorated_definition" => statement.child_by_field_name("definition"),
            "expression_statement" => parts(statement).first().copied(),
            _ => Some(statement),
        };
        let Some(statement) = statement else {
            continue;
        };
        match statement.kind() {
            "function_definition" | "class_definition" => {
                if let Some(name) = statement.child_by_field_name("name") {
                    names.insert(text(name, content).to_string());
                }
            }
            "import_statement" | "import_from_statement" => {
                python_imported(statement, content, &mut names);
            }
            "assignment" => python_assigned(statement, content, &mut names),
            _ => {}
        }
    }
    for node in every_node(root) {
        if node.kind() == "delete_statement" {
            let mut deleted = BTreeSet::new();
            identifiers(node, content, &mut deleted);
            names.retain(|name| !deleted.contains(name));
        }
    }
    names.retain(|name| !IMPLICIT.contains(&name.as_str()));
    names
}

/// `a = b = 1` and `a, b = pair`. `a: int` alone binds nothing.
fn python_assigned(assignment: Node, content: &str, names: &mut BTreeSet<String>) {
    let mut targets = Vec::new();
    let mut value = assignment;
    while value.kind() == "assignment" {
        let (Some(left), Some(right)) = (
            value.child_by_field_name("left"),
            value.child_by_field_name("right"),
        ) else {
            return;
        };
        targets.push(left);
        value = right;
    }
    for target in targets {
        let each = if matches!(target.kind(), "pattern_list" | "tuple_pattern") {
            parts(target)
        } else {
            vec![target]
        };
        for name in each {
            if name.kind() == "identifier" {
                names.insert(text(name, content).to_string());
            }
        }
    }
}

/// Whether the module can bind names that its text does not show.
fn python_dynamic(node: Node, content: &str) -> bool {
    match node.kind() {
        "wildcard_import" | "exec_statement" => true,
        "identifier" => {
            let word = text(node, content);
            // `model.eval()` is a method and not the builtin.
            let member = node
                .parent()
                .filter(|parent| parent.kind() == "attribute")
                .and_then(|parent| parent.child_by_field_name("attribute"))
                == Some(node);
            word == "__dict__" || (!member && DYNAMIC.contains(&word))
        }
        "attribute" => text(node, content) == "sys.modules",
        "import_from_statement" => {
            let module = node.child_by_field_name("module_name");
            let mut cursor = node.walk();
            module.is_some_and(|module| text(module, content) == "sys")
                && node
                    .children_by_field_name("name", &mut cursor)
                    .any(|name| text(name, content).starts_with("modules"))
        }
        _ => false,
    }
}

/// Every name that is bound outside a function or a class, in any branch, and
/// every name of a `global`.
fn python_possible(root: Node, content: &str) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    // With each node, whether it is inside a function or a class.
    let mut nodes = vec![(root, false)];
    while let Some((node, inside)) = nodes.pop() {
        if python_dynamic(node, content) {
            return None;
        }
        let mut below = inside;
        match node.kind() {
            "global_statement" => identifiers(node, content, &mut names),
            "function_definition" | "class_definition" | "lambda" => {
                if let Some(name) = node.child_by_field_name("name").filter(|_| !inside) {
                    names.insert(text(name, content).to_string());
                }
                below = true;
            }
            _ if inside => {}
            "import_statement" | "import_from_statement" => {
                python_imported(node, content, &mut names);
            }
            "assignment" if node.child_by_field_name("right").is_none() => {}
            "assignment" | "augmented_assignment" | "for_statement" => {
                if let Some(left) = node.child_by_field_name("left") {
                    identifiers(left, content, &mut names);
                }
            }
            "named_expression" => {
                if let Some(name) = node.child_by_field_name("name") {
                    identifiers(name, content, &mut names);
                }
            }
            "as_pattern" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    identifiers(alias, content, &mut names);
                }
            }
            "case_pattern" | "type_alias_statement" => identifiers(node, content, &mut names),
            _ => {}
        }
        nodes.extend(parts(node).into_iter().map(|part| (part, below)));
    }
    (!names.contains("__getattr__")).then_some(names)
}

/// The names of the `export` statements of the file, and those that
/// CommonJS surely gives.
fn script_sure(root: Node, content: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for statement in parts(root) {
        if statement.kind() == "export_statement" {
            let mut found = BTreeSet::new();
            // A statement that is not read in full gives nothing.
            if export_names(statement, content, &mut found).is_some() {
                names.append(&mut found);
            }
        }
    }
    let common = script_of(root, content);
    names.extend(common.sure.keys().map(|name| (*name).to_string()));
    for node in every_node(root) {
        let deletes = node.kind() == "unary_expression"
            && node
                .child_by_field_name("operator")
                .is_some_and(|operator| operator.kind() == "delete");
        if deletes
            && let Some(property) = node
                .child_by_field_name("argument")
                .and_then(|member| member.child_by_field_name("property"))
        {
            names.remove(text(property, content));
        }
    }
    names
}

/// Whether `this` is the first parameter of a TypeScript signature, which only
/// gives its type: `function f(this: A): void;`.
fn names_type_of_this(node: Node) -> bool {
    node.parent().is_some_and(|parent| {
        parent.kind() == "required_parameter" && parent.child_by_field_name("pattern") == Some(node)
    })
}

fn script_possible(root: Node, content: &str) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let (mut imports, mut exports, mut common) = (false, false, false);
    for statement in parts(root) {
        match statement.kind() {
            "import_statement" => imports = true,
            "export_statement" => {
                exports = true;
                export_names(statement, content, &mut names)?;
            }
            _ => {}
        }
    }
    // With each node, whether `this` is something else than `exports` there.
    let mut nodes = vec![(root, false)];
    while let Some((node, inside)) = nodes.pop() {
        let mut below = inside;
        match node.kind() {
            "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
            | "method_definition"
            | "class_body" => below = true,
            "this" if !inside && !names_type_of_this(node) => return None,
            "identifier" | "shorthand_property_identifier" => match text(node, content) {
                "eval" => return None,
                "exports" | "module" if node.kind() != "identifier" => return None,
                "exports" => {
                    common = true;
                    exports_use(node, content, &mut names)?;
                }
                "module" => {
                    common = true;
                    module_use(node, content, &mut names)?;
                }
                _ => {}
            },
            _ => {}
        }
        nodes.extend(parts(node).into_iter().map(|part| (part, below)));
    }
    // `import x from` gets `module.exports` of CommonJS, and of a file that is
    // no module at all.
    if common || (!imports && !exports) {
        names.insert("default".to_string());
    }
    Some(names)
}

/// `typeof x` and `x === y` keep nothing of `x`.
fn only_looks(parent: Node) -> bool {
    let operator = parent
        .child_by_field_name("operator")
        .map(|operator| operator.kind());
    match parent.kind() {
        "unary_expression" => operator == Some("typeof"),
        "binary_expression" => matches!(operator, Some("==" | "===" | "!=" | "!==")),
        _ => false,
    }
}

fn module_use(node: Node, content: &str, names: &mut BTreeSet<String>) -> Option<()> {
    let parent = node.parent()?;
    if only_looks(parent) {
        return Some(());
    }
    if parent.kind() != "member_expression" || parent.child_by_field_name("object") != Some(node) {
        return None;
    }
    let property = parent.child_by_field_name("property")?;
    if text(property, content) == "exports" {
        exports_use(parent, content, names)?;
    }
    Some(())
}

fn is_exports(node: Node, content: &str) -> bool {
    matches!(text(node, content), "exports" | "module.exports")
}

/// One use of `exports` or `module.exports`. Adds the names that it gives;
/// `None` when it can give others.
fn exports_use(node: Node, content: &str, names: &mut BTreeSet<String>) -> Option<()> {
    let parent = node.parent()?;
    if only_looks(parent) {
        return Some(());
    }
    if parent.kind() == "member_expression" && parent.child_by_field_name("object") == Some(node) {
        let property = text(parent.child_by_field_name("property")?, content);
        if property == "__proto__" {
            return None;
        }
        let assigned = parent.parent().is_some_and(|outer| {
            outer.kind() == "assignment_expression"
                && outer.child_by_field_name("left") == Some(parent)
        });
        if assigned {
            names.insert(property.to_string());
        }
        return Some(());
    }
    if parent.kind() != "assignment_expression" {
        return None;
    }
    // Every target of the chain is the module, and nothing keeps its value.
    let mut top = parent;
    while let Some(outer) = top.parent()
        && outer.kind() == "assignment_expression"
    {
        top = outer;
    }
    if top.parent()?.kind() != "expression_statement" {
        return None;
    }
    let mut value = top;
    while value.kind() == "assignment_expression" {
        if !is_exports(value.child_by_field_name("left")?, content) {
            return None;
        }
        value = value.child_by_field_name("right")?;
    }
    let value = unwrapped(value);
    if value.kind() == "object" {
        object_names(value, content, names)
    } else {
        is_exports(value, content).then_some(())
    }
}

/// The keys of `module.exports = { .. }`. A spread or a computed key can give
/// any name.
fn object_names(object: Node, content: &str, names: &mut BTreeSet<String>) -> Option<()> {
    for property in parts(object) {
        let key = match property.kind() {
            "shorthand_property_identifier" => property,
            "pair" => property.child_by_field_name("key")?,
            "method_definition" => property.child_by_field_name("name")?,
            _ => return None,
        };
        if key.kind() == "computed_property_name" {
            return None;
        }
        let name = string_of(key, content).unwrap_or_else(|| text(key, content));
        if name == "__proto__" {
            return None;
        }
        names.insert(name.to_string());
    }
    Some(())
}

/// The names of one `export` statement, values and types alike. `None` for one
/// that can give any name, such as `export *` and `export =`, or that has a
/// shape that is not listed here.
fn export_names(statement: Node, content: &str, names: &mut BTreeSet<String>) -> Option<()> {
    let mut cursor = statement.walk();
    let children: Vec<Node> = statement.children(&mut cursor).collect();
    let has = |kind: &str| children.iter().any(|child| child.kind() == kind);
    if has("=") {
        return None;
    }
    // `export as namespace X` names a global.
    if has("as") && has("namespace") {
        return Some(());
    }
    if has("default") {
        names.insert("default".to_string());
        return Some(());
    }
    if let Some(declaration) = statement.child_by_field_name("declaration") {
        return declared_names(declaration, content, names);
    }
    let mut read = false;
    for child in &children {
        match child.kind() {
            "export_clause" => {
                read = true;
                for specifier in parts(*child) {
                    let name = specifier
                        .child_by_field_name("alias")
                        .or_else(|| specifier.child_by_field_name("name"))?;
                    let name = string_of(name, content).unwrap_or_else(|| text(name, content));
                    names.insert(name.to_string());
                }
            }
            "namespace_export" => {
                read = true;
                let name = parts(*child).first().copied()?;
                let name = string_of(name, content).unwrap_or_else(|| text(name, content));
                names.insert(name.to_string());
            }
            "*" => return None,
            _ => {}
        }
    }
    read.then_some(())
}

fn declared_names(node: Node, content: &str, names: &mut BTreeSet<String>) -> Option<()> {
    match node.kind() {
        "lexical_declaration" | "variable_declaration" => {
            for declarator in parts(node) {
                let name = declarator.child_by_field_name("name")?;
                let bound = pattern_names(name, content);
                names.extend(bound.into_iter().map(str::to_string));
            }
        }
        "function_declaration"
        | "generator_function_declaration"
        | "function_signature"
        | "class_declaration"
        | "abstract_class_declaration"
        | "enum_declaration"
        | "interface_declaration"
        | "type_alias_declaration" => {
            let name = node.child_by_field_name("name")?;
            names.insert(text(name, content).to_string());
        }
        // `namespace A.B {}` gives `A`.
        "internal_module" | "module" => {
            let name = node.child_by_field_name("name")?;
            if name.kind() == "string" {
                return None;
            }
            let written = text(name, content);
            let first = written.split('.').next().unwrap_or(written);
            names.insert(first.trim().to_string());
        }
        "import_alias" => {
            let name = parts(node).first().copied()?;
            names.insert(text(name, content).to_string());
        }
        // `declare ..`; `declare global` has no declaration inside.
        "ambient_declaration" => {
            let inner = parts(node);
            if inner.is_empty() {
                return None;
            }
            for declaration in inner {
                declared_names(declaration, content, names)?;
            }
        }
        _ => return None,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names that `before` surely had and `after` cannot have.
    fn gone(path: &str, before: &str, after: &str) -> Vec<String> {
        let (Some(before), Some(after)) = (sure_names(path, before), possible_names(path, after))
        else {
            return Vec::new();
        };
        before.difference(&after).cloned().collect()
    }

    #[test]
    fn a_parameter_that_types_this_offers_no_name() {
        for kept in [
            "export function f(this: Foo, a: string): void;\n",
            "export type F = (this: Foo) => void;\n",
        ] {
            let before = format!("{kept}export const LIMIT = 1;\n");
            assert_eq!(gone("a.ts", &before, kept), ["LIMIT"], "{kept}");
        }
        // Here `this` is `exports`.
        let kept = "this.a = 1;\n";
        assert!(gone("a.js", "exports.b = 1;\n", kept).is_empty());
    }

    #[test]
    fn an_export_that_is_removed_or_renamed_is_gone() {
        let before = "export const A = 1, { B, c: C } = o;\nexport function f() {}\n\
            export class K {}\nexport type T = number;\nexport interface I {}\n\
            export enum E { x }\nexport default f;\nexport { g as h } from './g';\n\
            export declare const D: number;\nexport namespace N {}\n";
        assert_eq!(
            gone("x.ts", before, "export const Z = 1;\n"),
            [
                "A", "B", "C", "D", "E", "I", "K", "N", "T", "default", "f", "h"
            ]
        );
        assert!(gone("x.ts", before, before).is_empty());
    }

    #[test]
    fn a_name_that_is_offered_another_way_is_not_gone() {
        let before = "export const a = 1;\n";
        for after in [
            "const a = 1;\nexport { a };\n",
            "const b = 1;\nexport { b as a };\n",
            "export * from './other';\n",
            "export * as a from './other';\n",
            "export declare function a(x: number): void;\n",
            "export interface a {}\n",
            "exports.a = 1;\n",
            "if (x) { exports.a = 1; }\n",
            "module.exports.a = 1;\n",
            "module.exports = { a };\n",
            "module.exports = { ...rest };\n",
            "module.exports = make();\n",
            "module.exports = require('./other');\n",
            "Object.assign(module.exports, other);\n",
            "Object.defineProperty(exports, 'a', { get: f });\n",
            "exports[key] = 1;\n",
            "const self = module.exports;\nself.a = 1;\n",
            "this.a = 1;\n",
            "const b = 1;\nexport = b;\n",
            "export const b = (;\n",
        ] {
            assert!(gone("x.ts", before, after).is_empty(), "{after}");
        }
    }

    #[test]
    fn common_js_names_are_gone_when_surely_given_before() {
        let before = "exports.a = 1;\nif (x) { exports.b = 2; }\nmodule.exports.c = 3;\n";
        assert_eq!(gone("x.js", before, "exports.d = 1;\n"), ["a", "c"]);
        let before = "module.exports = { a, b: 2 };\n";
        let after = "if (require.main === module) main();\nmodule.exports = { b: 2 };\n";
        assert_eq!(gone("x.js", before, after), ["a"]);
    }

    #[test]
    fn a_default_of_common_js_is_always_there() {
        let before = "export default 1;\n";
        assert!(gone("x.js", before, "module.exports = {};\n").is_empty());
        assert!(gone("x.js", before, "const a = 1;\n").is_empty());
        assert_eq!(gone("x.js", before, "export const a = 1;\n"), ["default"]);
    }

    #[test]
    fn python_names_at_the_top_of_a_module() {
        let before = "import os\nimport a.b\nfrom z import y as w\nX = Y = 1\nP, Q = 1, 2\n\
            def f(): pass\nclass K: pass\nif c:\n    cond = 1\n__doc__ = 'd'\n";
        assert_eq!(
            gone("m.py", before, "__all__ = ['X']\n"),
            ["K", "P", "Q", "X", "Y", "a", "f", "os", "w"]
        );
    }

    #[test]
    fn python_names_that_can_still_be_bound_are_not_gone() {
        let before = "x = 1\n";
        for after in [
            "if c:\n    x = 1\n",
            "try:\n    from fast import x\nexcept ImportError:\n    x = None\n",
            "def set_up():\n    global x\n    x = 1\n",
            "for x in range(3): pass\n",
            "with open('f') as x: pass\n",
            "if (x := 1): pass\n",
            "import x\n",
            "from z import x\n",
            "from z import *\n",
            "def __getattr__(name): pass\n",
            "globals()['x'] = 1\n",
            "import sys\nsys.modules[__name__] = other\n",
            "y = (\n",
        ] {
            assert!(gone("m.py", before, after).is_empty(), "{after}");
        }
        for after in ["x: int\n", "x = 1\ndel x\ny = 1\n", "def f():\n    x = 1\n"] {
            let found = gone("m.py", before, after);
            // A `del` is read as a binding that may stay.
            assert_eq!(
                found.is_empty(),
                after.contains("del"),
                "{after}: {found:?}"
            );
        }
        assert!(gone("m.py", "x = 1\ndel x\n", "").is_empty());
    }

    #[test]
    fn stubs_and_declarations_are_not_read() {
        assert!(sure_names("m.pyi", "x = 1\n").is_none());
        assert!(sure_names("x.d.ts", "export const a: number;\n").is_none());
    }
}
