//! The objects that a module holds under a name (0911), for the `#val:` rows of
//! [`super::rows`]: `logger = Logger()`, `export const db: Db = open()`.
//!
//! A name has a row only when the file binds it once, at its top level and in
//! no branch. The row names the class as this file names it. What that name is
//! in another file is asked when the links are made.

use super::{parts, text};
use crate::index::call_facts::{loaded, pattern_names, string_of, unwrapped, written_members};
use crate::index::call_graph::{python_type, script_type_of};
use crate::index::languages::python::{capture_names, target_names};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::Node;

/// What the file says of the names that it reads.
#[derive(Default)]
struct Bound<'c> {
    /// How often each name gets a value.
    count: HashMap<&'c str, usize>,
    /// What a name is as a class or function: `class\t<name>` or `def\t<name>`
    /// of this file, or `from\t<module>\t<member>`.
    origins: HashMap<&'c str, String>,
    /// The names that are a module: the specifier, and the member of it for
    /// `from pkg import lib`.
    modules: HashMap<&'c str, (String, String)>,
    /// `name.attr = ..`, which can put another function in the place of a
    /// method.
    patched: HashMap<&'c str, BTreeSet<&'c str>>,
    /// The objects of a script that can have got any member,
    /// `Object.assign(kit, other)`.
    mixed: HashSet<&'c str>,
    /// The names that no row can be sure of.
    unsure: HashSet<&'c str>,
}

impl<'c> Bound<'c> {
    fn bind(&mut self, name: &'c str) {
        *self.count.entry(name).or_default() += 1;
    }

    fn once(&self, name: &str) -> bool {
        self.count.get(name) == Some(&1) && !self.unsure.contains(name)
    }

    /// How this file names `written`, a class or function: `Kit` or `lib.Kit`.
    fn origin(&self, written: &str) -> Option<String> {
        if let Some((holder, name)) = written.rsplit_once('.') {
            // `import a.b` binds `a` and makes `a.b.Kit` a name.
            let (module, member) = match self.modules.get(holder) {
                Some(found) if holder.contains('.') || self.once(holder) => found,
                _ => return None,
            };
            return Some(format!("through\t{module}\t{member}\t{name}"));
        }
        self.origins
            .get(written)
            .filter(|_| self.once(written))
            .cloned()
    }

    /// The lines of the row of an object with this value and written type.
    fn lines(&self, made: Option<String>, typed: Option<String>) -> Option<Vec<String>> {
        let mut lines: Vec<String> = made.into_iter().collect();
        lines.extend(typed.map(|typed| format!("type\t{typed}")));
        (!lines.is_empty()).then_some(lines)
    }

    /// The row of `name`, with what the file puts in the place of its methods.
    fn row(&self, name: &str, lines: &[String]) -> String {
        let mut lines = lines.to_vec();
        if let Some(patched) = self.patched.get(name) {
            let patched: Vec<&str> = patched.iter().copied().collect();
            lines.push(format!("holds\t{}", patched.join("\t")));
        }
        lines.join("\n")
    }
}

/// `(name, lines)` of each row.
pub(super) fn python_objects(root: Node, content: &str) -> Vec<(String, String)> {
    let mut bound = Bound::default();
    // A later `from x import *` can give any name again.
    let mut last_star = 0;
    // With each node, whether it is in the scope of the module.
    let mut nodes = vec![(root, true)];
    while let Some((node, module)) = nodes.pop() {
        let mut inside = module;
        match node.kind() {
            "function_definition" | "class_definition" => {
                inside = false;
                if module && let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    bound.bind(name);
                    let kind = if node.kind() == "class_definition" {
                        "class"
                    } else {
                        "def"
                    };
                    bound.origins.insert(name, format!("{kind}\t{name}"));
                }
            }
            "lambda" => inside = false,
            "global_statement" => {
                let names = parts(node).into_iter();
                bound.unsure.extend(names.map(|name| text(name, content)));
            }
            "assignment" | "augmented_assignment" => {
                if let Some(left) = node.child_by_field_name("left") {
                    // `name: T` alone binds nothing.
                    let binds = node.child_by_field_name("right").is_some();
                    if left.kind() == "attribute" {
                        patch(left, content, &mut bound);
                    } else if module && binds {
                        let mut names = Vec::new();
                        target_names(left, content, &mut names);
                        names.into_iter().for_each(|name| bound.bind(name));
                    }
                }
            }
            "for_statement" | "as_pattern" | "named_expression" | "delete_statement" => {
                let targets = match node.kind() {
                    "for_statement" => node.child_by_field_name("left"),
                    "as_pattern" => node.child_by_field_name("alias"),
                    "named_expression" => node.child_by_field_name("name"),
                    _ => Some(node),
                };
                if module && let Some(targets) = targets {
                    let mut names = Vec::new();
                    target_names(targets, content, &mut names);
                    names.into_iter().for_each(|name| bound.bind(name));
                }
            }
            // `type Kit = ..` of Python 3.12 binds `Kit`.
            "type_alias_statement" if module => {
                if let Some(name) = node.child_by_field_name("left") {
                    let name = text(name, content);
                    bound.unsure.insert(name.split('[').next().unwrap_or(name));
                }
            }
            "case_clause" if module => {
                let mut names = Vec::new();
                for part in parts(node) {
                    if part.kind() == "case_pattern" {
                        capture_names(part, content, &mut names);
                    }
                }
                for name in names {
                    bound.unsure.insert(name);
                }
            }
            "import_statement" if module => {
                let mut cursor = node.walk();
                for name in node.children_by_field_name("name", &mut cursor) {
                    if let Some(alias) = name.child_by_field_name("alias")
                        && let Some(path) = name.child_by_field_name("name")
                    {
                        let alias = text(alias, content);
                        bound.bind(alias);
                        let path = text(path, content).to_string();
                        bound.modules.insert(alias, (path, String::new()));
                    } else {
                        let path = text(name, content);
                        let first = path.split('.').next().unwrap_or(path);
                        // `import a.b` and `import a.c` are one `a`.
                        if !bound.modules.contains_key(first) {
                            bound.bind(first);
                            let module = (first.to_string(), String::new());
                            bound.modules.insert(first, module);
                        }
                        let module = (path.to_string(), String::new());
                        bound.modules.insert(path, module);
                    }
                }
            }
            "import_from_statement" if module => {
                if parts(node).iter().any(|p| p.kind() == "wildcard_import") {
                    last_star = last_star.max(node.start_byte());
                }
                let Some(from) = node.child_by_field_name("module_name") else {
                    continue;
                };
                let from = text(from, content);
                let mut cursor = node.walk();
                for name in node.children_by_field_name("name", &mut cursor) {
                    let member = name.child_by_field_name("name").unwrap_or(name);
                    let alias = name.child_by_field_name("alias").unwrap_or(member);
                    let (member, alias) = (text(member, content), text(alias, content));
                    bound.bind(alias);
                    bound
                        .origins
                        .insert(alias, format!("from\t{from}\t{member}"));
                    // It can be a module below `from` too.
                    let module = (from.to_string(), member.to_string());
                    bound.modules.insert(alias, module);
                }
            }
            "call" => {
                // `setattr(logger, "info", other)`.
                let function = node.child_by_field_name("function");
                if function.is_some_and(|function| text(function, content) == "setattr")
                    && let Some(first) = node
                        .child_by_field_name("arguments")
                        .and_then(|arguments| parts(arguments).first().copied())
                    && first.kind() == "identifier"
                {
                    bound.unsure.insert(text(first, content));
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        nodes.extend(
            node.named_children(&mut cursor)
                .map(|child| (child, inside)),
        );
    }
    let mut rows = BTreeMap::new();
    for statement in parts(root) {
        if statement.kind() != "expression_statement" || statement.start_byte() < last_star {
            continue;
        }
        let Some(assignment) = parts(statement).first().copied() else {
            continue;
        };
        let (Some(left), Some(right)) = (
            assignment.child_by_field_name("left"),
            assignment.child_by_field_name("right"),
        ) else {
            continue;
        };
        if assignment.kind() != "assignment" || left.kind() != "identifier" {
            continue;
        }
        let name = text(left, content);
        if !bound.once(name) {
            continue;
        }
        let mut value = right;
        while value.kind() == "parenthesized_expression"
            && let Some(inner) = parts(value).first().copied()
        {
            value = inner;
        }
        // Whether it is a class or a function is asked later.
        let made = value
            .child_by_field_name("function")
            .filter(|_| value.kind() == "call")
            .and_then(|function| bound.origin(text(function, content)))
            .map(|origin| format!("call\t{origin}"));
        let typed = assignment
            .child_by_field_name("type")
            .and_then(|written| python_type(text(written, content)))
            .and_then(|written| bound.origin(written));
        if let Some(lines) = bound.lines(made, typed) {
            rows.insert(name.to_string(), bound.row(name, &lines));
        }
    }
    rows.into_iter().collect()
}

/// Notes `object.name = ..` of Python.
fn patch<'c>(target: Node, content: &'c str, bound: &mut Bound<'c>) {
    if let (Some(object), Some(name)) = (
        target.child_by_field_name("object"),
        target.child_by_field_name("attribute"),
    ) && object.kind() == "identifier"
    {
        let patched = bound.patched.entry(text(object, content)).or_default();
        patched.insert(text(name, content));
    }
}

/// What a script exports under a name: a variable of it, or a value written at
/// the export itself.
enum Export<'t, 'c> {
    Local(&'c str),
    Value(Node<'t>),
}

/// `(exported name, lines)` of each row of a script.
pub(super) fn script_objects(root: Node, content: &str) -> Vec<(String, String)> {
    let mut bound = Bound::default();
    // How often each name is written to `exports`, and `module.exports` whole.
    let mut common: HashMap<&str, usize> = HashMap::new();
    let mut whole = 0;
    // With each node, whether it is outside functions and classes.
    let mut nodes = vec![(root, true)];
    while let Some((node, outside)) = nodes.pop() {
        let mut inside = outside;
        for (object, name) in written_members(node, content) {
            let object = text(object, content);
            // `exports.kit.go = ..` is of what is exported as `kit`.
            let object = object
                .strip_prefix("module.exports.")
                .or_else(|| object.strip_prefix("exports."))
                .unwrap_or(object);
            if let Some(name) = name {
                bound.patched.entry(object).or_default().insert(name);
            } else {
                bound.mixed.insert(object);
            }
        }
        match node.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration" => {
                inside = false;
                if outside && let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    let kind = if node.kind().contains("function") {
                        "def"
                    } else {
                        "class"
                    };
                    // `interface Kit` beside `class Kit` adds to it.
                    if node.kind() != "interface_declaration" {
                        bound.bind(name);
                    } else {
                        bound.count.entry(name).or_insert(1);
                    }
                    bound.origins.insert(name, format!("{kind}\t{name}"));
                }
            }
            "enum_declaration" if outside => {
                if let Some(name) = node.child_by_field_name("name") {
                    bound.bind(text(name, content));
                }
            }
            "function_expression" | "arrow_function" | "method_definition" | "class" => {
                inside = false;
            }
            "variable_declarator" if outside => {
                declared(node, content, &mut bound);
            }
            "import_statement" => imported(node, content, &mut bound),
            "assignment_expression"
            | "augmented_assignment_expression"
            | "update_expression"
            | "for_in_statement" => {
                let target = node
                    .child_by_field_name("left")
                    .or_else(|| node.child_by_field_name("argument"));
                // `for (const x of y)` declares a name of its block, and `var` one
                // of the function or the file.
                let declares = node
                    .child_by_field_name("kind")
                    .is_some_and(|kind| !outside || text(kind, content) != "var");
                if let Some(target) = target.filter(|_| !declares) {
                    let written = text(target, content);
                    let exported = written
                        .strip_prefix("module.exports.")
                        .or_else(|| written.strip_prefix("exports."));
                    if let Some(name) = exported {
                        *common.entry(name).or_default() += 1;
                    } else if written == "module.exports" {
                        whole += 1;
                    } else {
                        for name in pattern_names(target, content) {
                            bound.bind(name);
                        }
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        nodes.extend(
            node.named_children(&mut cursor)
                .map(|child| (child, inside)),
        );
    }

    // The values of the variables of the top level.
    let mut values: HashMap<&str, Vec<String>> = HashMap::new();
    let mut exports: Vec<(&str, Export)> = Vec::new();
    for statement in parts(root) {
        match statement.kind() {
            "lexical_declaration" | "variable_declaration" => {
                variables(statement, content, &bound, &mut values);
            }
            "export_statement" => {
                exported(statement, content, &bound, &mut values, &mut exports);
            }
            "expression_statement" => {
                let Some(assignment) = parts(statement).first().copied() else {
                    continue;
                };
                let (Some(left), Some(right)) = (
                    assignment.child_by_field_name("left"),
                    assignment.child_by_field_name("right"),
                ) else {
                    continue;
                };
                let written = text(left, content);
                let name = written
                    .strip_prefix("module.exports.")
                    .or_else(|| written.strip_prefix("exports."));
                if let Some(name) = name {
                    if common.get(name) == Some(&1) && whole == 0 {
                        exports.push((name, export_of(right, content)));
                    }
                } else if written == "module.exports"
                    && whole == 1
                    && unwrapped(right).kind() == "object"
                {
                    object_exported(unwrapped(right), content, &common, &mut exports);
                }
            }
            _ => {}
        }
    }

    let mut rows = BTreeMap::new();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for (name, _) in &exports {
        *seen.entry(*name).or_default() += 1;
    }
    for (name, export) in exports {
        if seen.get(name) != Some(&1) {
            continue;
        }
        let row = match export {
            Export::Local(local) if bound.mixed.contains(local) => None,
            Export::Local(local) => values.get(local).map(|lines| bound.row(local, lines)),
            Export::Value(_) if bound.mixed.contains(name) => None,
            Export::Value(value) => bound
                .lines(made(value, content, &bound), None)
                .map(|lines| bound.row(name, &lines)),
        };
        if let Some(row) = row {
            rows.insert(name.to_string(), row);
        }
    }
    rows.into_iter().collect()
}

fn export_of<'t, 'c>(value: Node<'t>, content: &'c str) -> Export<'t, 'c> {
    let inner = unwrapped(value);
    if inner.kind() == "identifier" {
        Export::Local(text(inner, content))
    } else {
        Export::Value(value)
    }
}

/// `module.exports = { a, b: c, d: new Kit() }`. A spread can give any name.
fn object_exported<'t, 'c>(
    object: Node<'t>,
    content: &'c str,
    common: &HashMap<&str, usize>,
    exports: &mut Vec<(&'c str, Export<'t, 'c>)>,
) {
    let properties = parts(object);
    if properties.iter().any(|one| one.kind() == "spread_element") {
        return;
    }
    for property in properties {
        let found = match property.kind() {
            "shorthand_property_identifier" => {
                let name = text(property, content);
                Some((name, Export::Local(name)))
            }
            "pair" => property
                .child_by_field_name("key")
                .zip(property.child_by_field_name("value"))
                .map(|(key, value)| {
                    let key = string_of(key, content).unwrap_or_else(|| text(key, content));
                    (key, export_of(value, content))
                }),
            _ => None,
        };
        exports.extend(found.filter(|(name, _)| !common.contains_key(name)));
    }
}

/// The names that a declarator binds, and what they are as a class, a function
/// or a module.
fn declared<'c>(declarator: Node, content: &'c str, bound: &mut Bound<'c>) {
    let Some(name) = declarator.child_by_field_name("name") else {
        return;
    };
    for one in pattern_names(name, content) {
        bound.bind(one);
    }
    let Some(value) = declarator.child_by_field_name("value") else {
        return;
    };
    if let Some(module) = loaded(value, content) {
        if name.kind() == "identifier" {
            let name = text(name, content);
            bound.origins.insert(name, format!("itself\t{module}"));
            let module = (module.to_string(), String::new());
            bound.modules.insert(name, module);
        } else {
            // `const { Kit, Db: Other } = require('./kit')`
            for property in parts(name) {
                let found = match property.kind() {
                    "shorthand_property_identifier_pattern" => {
                        let name = text(property, content);
                        Some((name, name))
                    }
                    "pair_pattern" => property
                        .child_by_field_name("key")
                        .zip(property.child_by_field_name("value"))
                        .map(|(key, value)| (text(key, content), text(value, content))),
                    _ => None,
                };
                if let Some((member, alias)) = found {
                    let line = format!("from\t{module}\t{member}");
                    bound.origins.insert(alias, line);
                }
            }
        }
    } else if name.kind() == "identifier"
        && matches!(
            unwrapped(value).kind(),
            "arrow_function" | "function_expression"
        )
    {
        let name = text(name, content);
        bound.origins.insert(name, format!("def\t{name}"));
    }
}

fn imported<'c>(statement: Node, content: &'c str, bound: &mut Bound<'c>) {
    let source = statement
        .child_by_field_name("source")
        .and_then(|source| string_of(source, content));
    let Some(module) = source else {
        return;
    };
    let clauses = parts(statement).into_iter();
    for clause in clauses.filter(|clause| clause.kind() == "import_clause") {
        for part in parts(clause) {
            match part.kind() {
                "identifier" => {
                    let name = text(part, content);
                    bound.bind(name);
                    let line = format!("from\t{module}\tdefault");
                    bound.origins.insert(name, line);
                }
                "namespace_import" => {
                    if let Some(name) = parts(part).first() {
                        let name = text(*name, content);
                        bound.bind(name);
                        let module = (module.to_string(), String::new());
                        bound.modules.insert(name, module);
                    }
                }
                "named_imports" => {
                    for specifier in parts(part) {
                        if let Some(name) = specifier.child_by_field_name("name") {
                            let alias = specifier.child_by_field_name("alias").unwrap_or(name);
                            let alias = text(alias, content);
                            bound.bind(alias);
                            let line = format!("from\t{module}\t{}", text(name, content));
                            bound.origins.insert(alias, line);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// What `new Kit()` or `make()` says of the object.
fn made(value: Node, content: &str, bound: &Bound) -> Option<String> {
    let mut value = value;
    let mut awaited = false;
    // As `unwrapped`, which does not say whether it passed an `await`.
    while matches!(
        value.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
            | "await_expression"
    ) {
        awaited |= value.kind() == "await_expression";
        value = *parts(value).first()?;
    }
    let (kind, field) = match value.kind() {
        "new_expression" if !awaited => ("new", "constructor"),
        "call_expression" if awaited => ("await", "function"),
        "call_expression" => ("call", "function"),
        _ => return None,
    };
    let origin = bound.origin(text(value.child_by_field_name(field)?, content))?;
    Some(format!("{kind}\t{origin}"))
}

/// The values of `const a = new A(), b: B = make()` of the top level.
fn variables<'c>(
    statement: Node,
    content: &'c str,
    bound: &Bound,
    values: &mut HashMap<&'c str, Vec<String>>,
) {
    for declarator in parts(statement) {
        let Some(name) = declarator.child_by_field_name("name") else {
            continue;
        };
        if name.kind() != "identifier" || !bound.once(text(name, content)) {
            continue;
        }
        let made = declarator
            .child_by_field_name("value")
            .and_then(|value| made(value, content, bound));
        let typed = declarator
            .child_by_field_name("type")
            .and_then(|annotation| parts(annotation).first().copied())
            .and_then(|written| script_type_of(written, content))
            .and_then(|(written, _)| bound.origin(written));
        if let Some(lines) = bound.lines(made, typed) {
            values.insert(text(name, content), lines);
        }
    }
}

fn exported<'t, 'c>(
    statement: Node<'t>,
    content: &'c str,
    bound: &Bound,
    values: &mut HashMap<&'c str, Vec<String>>,
    exports: &mut Vec<(&'c str, Export<'t, 'c>)>,
) {
    let mut cursor = statement.walk();
    let default = statement
        .children(&mut cursor)
        .any(|child| child.kind() == "default");
    if let Some(declaration) = statement.child_by_field_name("declaration") {
        if matches!(
            declaration.kind(),
            "lexical_declaration" | "variable_declaration"
        ) {
            variables(declaration, content, bound, values);
            for declarator in parts(declaration) {
                if let Some(name) = declarator.child_by_field_name("name") {
                    let name = text(name, content);
                    exports.push((name, Export::Local(name)));
                }
            }
        }
        return;
    }
    if default {
        if let Some(value) = statement.child_by_field_name("value") {
            exports.push(("default", export_of(value, content)));
        }
        return;
    }
    // `export { a } from './b'` is followed by the rows of the names.
    if statement.child_by_field_name("source").is_some() {
        return;
    }
    let clauses = parts(statement).into_iter();
    for clause in clauses.filter(|clause| clause.kind() == "export_clause") {
        for specifier in parts(clause) {
            if let Some(name) = specifier.child_by_field_name("name") {
                let alias = specifier.child_by_field_name("alias").unwrap_or(name);
                let local = Export::Local(text(name, content));
                exports.push((text(alias, content), local));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tree_sitter::Parser;

    /// The rows of `content` as `name=line|line`.
    fn objects(file: &str, content: &str) -> Vec<String> {
        let python = file.ends_with(".py");
        let language = if python {
            tree_sitter_python::LANGUAGE.into()
        } else {
            crate::index::languages::typescript::select_ts_language(Some(Path::new(file)))
        };
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = crate::index::syntax_tree::parse(&mut parser, content).unwrap();
        let read = if python {
            python_objects
        } else {
            script_objects
        };
        read(tree.root_node(), content)
            .into_iter()
            .map(|(name, lines)| {
                let lines = lines.replace('\t', " ").replace('\n', "|");
                format!("{name}={lines}")
            })
            .collect()
    }

    #[test]
    fn a_python_name_bound_once_at_the_top_has_a_row() {
        let code = "import lib\nfrom k import Kit\nclass Own: pass\n\
                    a = Kit()\nb: Own = make()\nc = lib.Db()\nd = Own()\nd.run = print\n\
                    e = Own()\ne = Own()\nif x:\n    f = Own()\ng = Own()\n\
                    def set():\n    global g\nh = Own()\ndel h\ni = dict()\n";
        assert_eq!(
            objects("m.py", code),
            [
                "a=call from k Kit",
                "b=type class Own",
                "c=call through lib  Db",
                "d=call class Own|holds run",
            ]
        );
    }

    #[test]
    fn a_script_exports_the_objects_that_it_binds_once() {
        let code = "import * as lib from './lib';\nclass Own {}\n\
                    export const a = new Own();\nconst b = new lib.Db();\n\
                    export { b as c };\nexport default new Own();\n\
                    export let d = new Own();\nd = other;\n\
                    export let e;\nfunction f() { e = new Own(); }\n\
                    export const g: Own = await make();\nconst hidden = new Own();\n";
        assert_eq!(
            objects("m.ts", code),
            [
                "a=new class Own",
                "c=new through ./lib  Db",
                "default=new class Own",
                "g=type class Own",
            ]
        );
    }

    #[test]
    fn a_member_that_a_script_puts_on_an_object_is_noted() {
        let code = "class K {}\nexport const a = new K(), b = new K(), c = new K(), \
                    d = new K(), e = new K(), f = new K(), g = new K(), h = new K();\n\
                    Object.assign(a, { go() {}, off: 1 });\nObject.assign(b, other);\n\
                    Object.defineProperty(c, 'go', {});\nd['go'] = 1;\ne[key] = 1;\n\
                    Object.assign({}, f);\n[g.go] = [1];\n\
                    function late() { Object.assign(h, { ...other }); }\n";
        assert_eq!(
            objects("m.ts", code),
            [
                "a=new class K|holds go off",
                "c=new class K|holds go",
                "d=new class K|holds go",
                "f=new class K",
                "g=new class K|holds go",
            ]
        );
        let code = "class K {}\nvar a = new K();\nfor (var a of xs) {}\nvar b = new K();\n\
                    function f() { for (var b of xs) {} }\nexports.a = a;\nexports.b = b;\n\
                    exports.c = new K();\nexports.c.go = 1;\n";
        assert_eq!(
            objects("m.js", code),
            ["b=new class K", "c=new class K|holds go"]
        );
        let code = "class K: pass\na = K()\ntype a = int\nb = K()\n";
        assert_eq!(objects("m.py", code), ["b=call class K"]);
    }

    #[test]
    fn a_commonjs_module_has_rows_for_what_it_exports() {
        let code = "const { Kit } = require('./kit');\nconst a = new Kit();\n\
                    module.exports = { a, b: new Kit() };\n";
        assert_eq!(
            objects("m.js", code),
            ["a=new from ./kit Kit", "b=new from ./kit Kit"]
        );
    }
}
