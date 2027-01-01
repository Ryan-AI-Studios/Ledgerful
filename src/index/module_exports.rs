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
//! - `class <name>`: a class that a script declares (0818);
//! - `class <name>`: also a class of Python (0822);
//! - `space <name>`: a namespace of a script, whose exported functions have
//!   rows of [`GIVEN_MEMBER`] (0900);
//! - `other`: a value that is no function.
//!
//! A row [`GIVEN_TYPE`] with an exported name is for a written type only
//! (0847): the name of the interface with a method, or of the class exported as
//! a type only, that the file declares, or `from\tmodule\tmember` for a name
//! from elsewhere that is imported or exported as a type only.
//!
//! A row [`GIVEN_CTOR`] with a name says that the class of this name surely
//! declares its constructor, see [`constructors`] (0822). Its line is empty,
//! but for two cases of Python (0902): `__new__`, or the `__init__` of a
//! decorated class, which only a call of the class runs, and [`CTOR_OF_ENUM`]
//! for the `__init__` of an enum, which only `super()` runs.
//!
//! A row [`GIVEN_MADE`] with a name says that the class of this name surely is
//! one class that declares no constructor: who makes an object of it uses the
//! class itself (0899).
//!
//! A row [`GIVEN_OBJECT`] with a class name says what a call on an object of
//! the class may not be (0845), and so what a call on a Python class itself may
//! not be (0850): its lines are the names that are no method. A
//! Python file has one for each class whose methods are sure, and without one
//! no such call is linked. A script has one only for a class or function with
//! such a name: a `get` or `set`, a `static` function without one for the
//! objects, or a method of the body that the prototype gets again.
//!
//! A row [`GIVEN_ABOVE`] with a class name says what is surely above the class
//! (0898), one line after the other in the order in which a method is looked
//! up. A script has the names that the class declares, as `holds` and the names,
//! and the class after `extends` in the forms `class`, `def`, `from` and `mod`.
//! Python has the classes of the file as `class <name>`, up to `base <name>` for
//! one that the file imports under this name, or `other` where the order or the
//! class is not sure.
//!
//! A row [`GIVEN_BASES`] with a class name holds the bases of a class of Python
//! as written, one a line (0906), see `SelfClasses::written_rows`, for the order
//! in which Python asks them. A class with a row [`GIVEN_OBJECT`] and without
//! this one has none.
//!
//! A row [`GIVEN_SEVERAL`] with a name says that a class of Python has this
//! imported class and others as bases: Python can ask those before the classes
//! above it.
//!
//! A row [`GIVEN_RETURN`] with `make` or `Kit.create` holds the class that the
//! return type of this function or method of Python names, with `await` and a
//! tab before it for an `async def` (0903), see [`returns`]. The name can have
//! the module in front of the class, `models.Kit` (0904).
//!
//! TypeScript has such rows too (0907), with `await` before a `Promise<..>`.
//! The rest says where the class comes from, as the file of the function need
//! not export it: `this`, `class\t<name>` for a class or interface of the file,
//! or `from\tmodule\tmember` for one that it imports, also as a type only.
//!
//! [`GIVEN_STAR`] holds the modules of which the file passes on every name.
//!
//! A row [`GIVEN_VALUE`] with a name says of which class the object is that a
//! Python file holds under it, or that a script exports under it (0911), see
//! [`objects`]. It has up to one line `new` (a construction of a script),
//! `call` or `await` (also a construction of Python), one line `type` (the
//! written type), and one line `holds` with the methods that the file gives
//! another value. A class or function is `class <name>` or `def <name>` of the
//! file, `from <module> <member>`, `through <module> <member> <name>` for
//! `lib.Kit`, or `itself <module>` for `require`.
//!
//! A row [`GIVEN_FIELD`] with the name of a class, interface or object type
//! alias of TypeScript has one line for each field whose written type is a
//! class or interface (0912), see [`field_types`]: the field, a tab and
//! `class <name>`, `from <module> <member>` or `shape <name>` (an object type,
//! also one written in place, `Ctx.nested`). A type that extends something also
//! has its other names, alone, and a line `^` for each base, `^ ?` for one that
//! is not followed. A row [`GIVEN_FIELD_AS`] says the local name of a type that
//! is given out under another, and in a file with `export *` under its own.
//!
//! A row [`GIVEN_MEMBER`] with `X.name` says what `X.name = Y` of a script
//! gives the function or class `X` of the file (0846): the one line of `Y`, in
//! the forms `def`, `class`, `from` and `mod`. Such a row also says that a
//! namespace `X` of the file exports the function `name` (0900).
//!
//! A row [`GIVEN_ITSELF`] says which function `module.exports` of a script is
//! (0814), the parts separated by a tab:
//!
//! - `def <name>`: the function that the file declares under this name;
//! - `class <name>`: a class instead (0818);
//! - `expr <own> <name>`: a function written there, with its own name and that
//!   of `exports.name = ..` around it, each perhaps empty.

pub(crate) mod constructors;
mod field_types;
mod namespaces;
mod objects;
pub(crate) mod offered;
mod returns;

use crate::index::bindings::FileBinding;
use crate::index::call_facts::{loaded, pattern_names, string_of, taken_property, unwrapped};
use crate::index::languages::python::{capture_names, self_classes, target_names};
use crate::index::languages::typescript::{function_value, member_values};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use tree_sitter::Node;

pub(crate) const GIVEN: &str = "#out";
pub(crate) const GIVEN_NAME: &str = "#out:";
pub(crate) const GIVEN_STAR: &str = "#out:*";
pub(crate) const GIVEN_ITSELF: &str = "#itself";
pub(crate) const GIVEN_CTOR: &str = "#ctor:";
pub(crate) const CTOR_OF_ENUM: &str = "enum";
pub(crate) const GIVEN_MADE: &str = "#made:";
pub(crate) const GIVEN_OBJECT: &str = "#obj:";
pub(crate) const GIVEN_MEMBER: &str = "#member:";
pub(crate) const GIVEN_ABOVE: &str = "#above:";
pub(crate) const GIVEN_SEVERAL: &str = "#several:";
pub(crate) const GIVEN_RETURN: &str = "#ret:";
pub(crate) const GIVEN_BASES: &str = "#bases:";
pub(crate) const GIVEN_VALUE: &str = "#val:";
/// The fields of a type of a script with their classes (0912).
pub(crate) const GIVEN_FIELD: &str = "#field:";
/// Under which local name a script declares the type that it gives out so.
pub(crate) const GIVEN_FIELD_AS: &str = "#fieldas:";
/// What a written type can take from a script beside its values (0847).
pub(crate) const GIVEN_TYPE: &str = "#type:";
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
    let mut members = Vec::new();
    // By class, the lines of its row.
    let mut above: Vec<(&str, String)> = Vec::new();
    let itself = if python {
        read_python(root, content, &mut given);
        None
    } else {
        read_script(root, content, &mut given, &mut members, &mut above)
    };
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
    rows.extend(itself.map(|line| row(GIVEN_ITSELF.to_string(), line)));
    if !python {
        rows.extend(
            exported_types(root, content)
                .into_iter()
                .map(|(exported, line)| row(format!("{GIVEN_TYPE}{exported}"), line)),
        );
    }
    if !python {
        rows.extend(
            field_types::script_fields(root, content)
                .into_iter()
                .map(|(key, lines)| row(key, lines)),
        );
    }
    let returns = if python {
        returns::python_returns(root, content)
    } else {
        returns::script_returns(root, content)
    };
    rows.extend(
        returns
            .into_iter()
            .map(|(name, line)| row(format!("{GIVEN_RETURN}{name}"), line)),
    );
    let values = if python {
        objects::python_objects(root, content)
    } else {
        objects::script_objects(root, content)
    };
    rows.extend(
        values
            .into_iter()
            .map(|(name, lines)| row(format!("{GIVEN_VALUE}{name}"), lines)),
    );
    rows.extend(
        members
            .into_iter()
            .map(|(member, line)| row(format!("{GIVEN_MEMBER}{member}"), line)),
    );
    let mut objects: Vec<(&str, BTreeSet<&str>)> = Vec::new();
    let mut several = BTreeSet::new();
    let mut written: Vec<(&str, String)> = Vec::new();
    let (built, bare): (Vec<(&str, &str)>, Vec<&str>) = if python {
        let classes = constructors::python_classes(root, content);
        // Also without a class that gets rows of its own, as `several` is for the
        // whole file: a class with an unknown decorator has bases too.
        if content.contains("class") {
            let read = self_classes(root, content, &classes);
            above.extend(classes.objects().filter_map(|name| {
                let lines = read.lines_above(name);
                (!lines.is_empty()).then(|| (name, lines.join("\n")))
            }));
            several = read.beside_others();
            let mut values = read.object_values();
            let plain = classes.objects();
            objects.extend(plain.filter_map(|name| Some((name, values.remove(name)?))));
            // A class with a row of `#obj:` and none of `#bases:` has no bases.
            let listed: HashSet<&str> = objects.iter().map(|(name, _)| *name).collect();
            written.extend(
                read.written_rows()
                    .iter()
                    .filter(|(name, lines)| !lines.is_empty() || !listed.contains(name))
                    .map(|(name, lines)| (*name, lines.join("\n"))),
            );
        }
        (classes.declaring().collect(), classes.bare().collect())
    } else {
        objects.extend(constructors::script_hidden(root, content));
        let (built, bare) = constructors::script_classes(root, content);
        let built = built.into_iter().map(|name| (name, ""));
        (built.collect(), bare.into_iter().collect())
    };
    rows.extend(objects.into_iter().map(|(name, values)| {
        let values: Vec<&str> = values.into_iter().collect();
        row(format!("{GIVEN_OBJECT}{name}"), values.join("\n"))
    }));
    rows.extend(
        above
            .into_iter()
            .map(|(name, lines)| row(format!("{GIVEN_ABOVE}{name}"), lines)),
    );
    rows.extend(
        written
            .into_iter()
            .map(|(name, lines)| row(format!("{GIVEN_BASES}{name}"), lines)),
    );
    rows.extend(
        several
            .into_iter()
            .map(|name| row(format!("{GIVEN_SEVERAL}{name}"), String::new())),
    );
    rows.extend(
        built
            .into_iter()
            .map(|(name, line)| row(format!("{GIVEN_CTOR}{name}"), line.to_string())),
    );
    rows.extend(
        bare.into_iter()
            .map(|name| row(format!("{GIVEN_MADE}{name}"), String::new())),
    );
    rows
}

/// What a written type can take from a script beside its values (0847), by the
/// name under which the script gives it: the own name of an exported interface
/// with a method, or of a class that is exported as a type only, and
/// `from\tmodule\tmember` for a name from elsewhere that is imported or
/// exported as a type only.
fn exported_types(root: Node, content: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    if !content.contains("interface") && !content.contains("type") {
        return found;
    }
    let text = |node: Node| node.utf8_text(content.as_bytes()).unwrap_or_default();
    let module_of = |statement: Node| {
        statement
            .child_by_field_name("source")
            .and_then(|source| string_of(source, content))
    };
    let mut cursor = root.walk();
    let statements: Vec<Node> = root.named_children(&mut cursor).collect();
    // What the file declares that can be given as a type, each with whether it
    // is an interface.
    let mut declared: HashMap<&str, bool> = HashMap::new();
    // What an import takes from elsewhere, each with whether as a type only.
    let mut taken: HashMap<&str, (String, bool)> = HashMap::new();
    // The name it is given as, its own name and whether as a type only.
    let mut exported: Vec<(&str, &str, bool)> = Vec::new();
    for statement in statements {
        if statement.kind() == "import_statement" {
            let Some(module) = module_of(statement) else {
                continue;
            };
            let all = is_type(statement);
            let mut cursor = statement.walk();
            for clause in statement.named_children(&mut cursor) {
                if clause.kind() != "import_clause" {
                    continue;
                }
                let mut cursor = clause.walk();
                for part in clause.named_children(&mut cursor) {
                    if part.kind() == "identifier" {
                        let line = format!("from\t{module}\tdefault");
                        taken.insert(text(part), (line, all));
                    }
                    if part.kind() != "named_imports" {
                        continue;
                    }
                    let mut cursor = part.walk();
                    for specifier in part.named_children(&mut cursor) {
                        if let Some(name) = specifier.child_by_field_name("name") {
                            let bound = specifier.child_by_field_name("alias").unwrap_or(name);
                            let line = format!("from\t{module}\t{}", text(name));
                            taken.insert(text(bound), (line, all || is_type(specifier)));
                        }
                    }
                }
            }
            continue;
        }
        let exports = statement.kind() == "export_statement";
        let mut cursor = statement.walk();
        let default = statement
            .children(&mut cursor)
            .any(|child| child.kind() == "default");
        let declaration = if exports {
            statement.child_by_field_name("declaration")
        } else {
            Some(statement)
        };
        if let Some(declaration) = declaration
            && let Some(name) = declaration.child_by_field_name("name")
        {
            let name = text(name);
            let interface = declaration.kind() == "interface_declaration";
            let class = matches!(
                declaration.kind(),
                "class_declaration" | "abstract_class_declaration"
            );
            let has_method = || {
                declaration.child_by_field_name("body").is_some_and(|body| {
                    let mut cursor = body.walk();
                    body.named_children(&mut cursor)
                        .any(|member| member.kind() == "method_signature")
                })
            };
            if class || (interface && has_method()) {
                declared.insert(name, interface);
                if exports && interface {
                    exported.push((if default { "default" } else { name }, name, false));
                }
            }
        }
        if !exports {
            continue;
        }
        // `export type { .. }`.
        let all = is_type(statement);
        let module = module_of(statement);
        // `export default I`.
        if default && let Some(value) = statement.child_by_field_name("value") {
            exported.push(("default", text(value), false));
        }
        let mut cursor = statement.walk();
        for clause in statement.named_children(&mut cursor) {
            if clause.kind() != "export_clause" {
                continue;
            }
            let mut cursor = clause.walk();
            for specifier in clause.named_children(&mut cursor) {
                let Some(name) = specifier.child_by_field_name("name") else {
                    continue;
                };
                let alias = specifier.child_by_field_name("alias").unwrap_or(name);
                let only_type = all || is_type(specifier);
                match module {
                    // A value that is passed on has its own row.
                    Some(module) if only_type => {
                        let line = format!("from\t{module}\t{}", text(name));
                        found.insert(text(alias).to_string(), line);
                    }
                    Some(_) => {}
                    None => exported.push((text(alias), text(name), only_type)),
                }
            }
        }
    }
    for (as_name, name, only_type) in exported {
        let line = match declared.get(name) {
            // A class that is exported as a value has its own row.
            Some(&interface) if interface || only_type => Some(name.to_string()),
            Some(_) => None,
            // A value that is imported and exported as one has its own row.
            None => taken
                .get(name)
                .filter(|(_, type_only)| *type_only || only_type)
                .map(|(line, _)| line.clone()),
        };
        if let Some(line) = line {
            found.insert(as_name.to_string(), line);
        }
    }
    found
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
                    let name = text(name, content);
                    bind(given, name, format!("class\t{name}"), branch);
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
            "augmented_assignment" => {
                if let Some(left) = node.child_by_field_name("left") {
                    other_targets(left, content, given);
                }
            }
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
            "with_statement" => {
                let branch = branch || suppresses(node, content);
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, branch)));
            }
            "try_statement" => nodes.extend(ways_of_try(node, branch)),
            "module"
            | "block"
            | "expression_statement"
            | "finally_clause"
            | "with_clause"
            | "with_item" => {
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, branch)));
            }
            "if_statement"
            | "elif_clause"
            | "else_clause"
            | "except_group_clause"
            | "while_statement"
            | "match_statement"
            | "case_clause" => {
                let mut names = Vec::new();
                for part in parts(node) {
                    if part.kind() == "case_pattern" {
                        capture_names(part, content, &mut names);
                    }
                }
                for name in names {
                    add(given, name, "other".to_string());
                }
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

/// The parts of a `try`, the last one first, each with whether it is in a
/// branch: `finally` always runs.
fn ways_of_try(node: Node<'_>, branch: bool) -> Vec<(Node<'_>, bool)> {
    let mut ways: Vec<_> = parts(node)
        .into_iter()
        .map(|part| (part, branch || part.kind() != "finally_clause"))
        .collect();
    ways.reverse();
    ways
}

/// Whether this `with` of Python goes on after an error in its body, as
/// `with suppress(ImportError):` does. The body is a branch then.
pub(crate) fn suppresses(node: Node, content: &str) -> bool {
    let mut nodes: Vec<Node> = parts(node)
        .into_iter()
        .filter(|part| part.kind() == "with_clause")
        .collect();
    while let Some(node) = nodes.pop() {
        if node.kind() == "call" {
            let function = node.child_by_field_name("function");
            let name = function.map_or("", |function| text(function, content));
            if name.rsplit('.').next() == Some("suppress") {
                return true;
            }
        } else {
            nodes.extend(parts(node));
        }
    }
    false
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

fn python_value(target: Node, value: Node, content: &str, branch: bool, given: &mut Given) {
    if target.kind() != "identifier" {
        other_targets(target, content, given);
        return;
    }
    let name = text(target, content);
    // `a if x else b` is one of the two.
    let mut values = vec![value];
    let mut lines = Vec::new();
    // One of them is what the name was before.
    let mut kept = false;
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
            "identifier" if text(value, content) == name => {
                kept = true;
                continue;
            }
            "identifier" => format!("same\t{}", text(value, content)),
            _ => match attribute_of(value, content) {
                Some((holder, member)) => format!("attr\t{holder}\t{member}"),
                // `f = wrap(f)` is still `f`.
                None if uses_name(value, name, content) => {
                    kept = true;
                    continue;
                }
                None => "other".to_string(),
            },
        };
        lines.push(line);
    }
    for (i, line) in lines.into_iter().enumerate() {
        // The second value is one more.
        bind(given, name, line, branch || kept || i > 0);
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
    /// A class that the file declares under this name (0818).
    Class(&'c str),
    /// The value of `exports.name = function ..`.
    Exported(&'c str),
    /// Another name of the file, as the block with this number sees it.
    Local(&'c str, usize),
    From(&'c str, &'c str),
    Module(&'c str),
    /// A namespace of the file (0900).
    Space(&'c str),
    /// A property of a name of the file, `Member(name, property, block)`.
    Member(&'c str, &'c str, usize),
    Other,
}

/// What one `module.exports = ..` makes the module itself (0814).
#[derive(Clone, Copy)]
enum Whole<'c> {
    /// A function written there, with its own name and that of
    /// `exports.name = ..` around it, each perhaps empty.
    Written(&'c str, &'c str),
    /// A name of the file, as the block with this number sees it.
    Named(&'c str, usize),
    Other,
}

/// More values of one name than these are as good as unknown.
const MAX_WAYS: usize = 8;

/// More modules than these that can each take the place of a name are too many.
const MAX_LATER: usize = 32;

#[derive(Default)]
struct Script<'c> {
    /// For each block outside a function the one around it. The file is the
    /// first.
    blocks: Vec<usize>,
    /// By block and name: all that the name can be. Nothing for `var a;`.
    locals: HashMap<(usize, &'c str), Vec<Origin<'c>>>,
    /// `a = ..` with the block where it stands. The declaration can come later.
    assigned: Vec<(usize, &'c str, Origin<'c>)>,
    /// The names of the functions that it declares.
    functions: HashSet<&'c str>,
    /// `export ..`
    exports: Vec<(&'c str, Origin<'c>)>,
    stars: Vec<&'c str>,
    /// `exports.a = ..` and `module.exports = ..`. The last one of them counts,
    /// and each that is in a branch.
    common: Vec<(&'c str, Origin<'c>)>,
    /// `module.exports = { ...require(..) }`, with the number of statements and
    /// properties before.
    common_spread: Vec<(&'c str, usize)>,
    /// `module.exports = require(..)`, with the same number.
    common_whole: Vec<(&'c str, usize)>,
    /// For a name in `common` the last statement that surely gave it.
    sure: HashMap<&'c str, usize>,
    /// How many statements gave something.
    steps: usize,
    /// `module.exports` is another object than `exports` now.
    replaced: bool,
    /// It is, if some branch ran.
    maybe_replaced: bool,
    /// `module.exports` is a value that nothing tells, perhaps in a branch only,
    /// with the same number.
    unknown: Option<usize>,
    /// What `module.exports` itself can be: the last `module.exports = ..`, and
    /// each that is in a branch.
    itself: Vec<Whole<'c>>,
    /// Where the last function stands that is written there.
    written: Option<Range<usize>>,
}

impl<'c> Script<'c> {
    /// `exports.name = ..`
    fn give(&mut self, name: &'c str, origin: Origin<'c>, branch: bool) {
        self.steps += 1;
        if !branch {
            self.common.retain(|(other, _)| *other != name);
            self.sure.insert(name, self.steps);
        }
        self.common.push((name, origin));
    }

    /// `module.exports` is something else from here on.
    fn forget(&mut self) {
        self.common.clear();
        self.common_spread.clear();
        self.common_whole.clear();
        self.sure.clear();
        self.maybe_replaced = false;
        self.unknown = None;
        self.itself.clear();
        self.written = None;
    }

    fn declare(&mut self, block: usize, name: &'c str, origin: Origin<'c>) {
        if matches!(origin, Origin::Function(_)) {
            self.functions.insert(name);
        }
        self.hold(block, name, origin);
    }

    /// `name` can also be `origin`.
    fn hold(&mut self, block: usize, name: &'c str, origin: Origin<'c>) {
        let ways = self.locals.entry((block, name)).or_default();
        if ways.len() < MAX_WAYS {
            ways.push(origin);
        } else {
            *ways = vec![Origin::Other; MAX_WAYS];
        }
    }

    /// Names of a pattern, a loop or a `catch`: nothing tells their value.
    fn declare_others(&mut self, block: usize, pattern: Node, content: &'c str) {
        for name in pattern_names(pattern, content) {
            self.declare(block, name, Origin::Other);
        }
    }

    /// Adds what the names of the file are assigned.
    fn assign(&mut self) {
        for (block, name, origin) in std::mem::take(&mut self.assigned) {
            let declared = match self.block_of(name, block) {
                Some(declared) => declared,
                // Declared in a block, which a script can see outside it.
                None if self.functions.contains(name) => {
                    self.hold(0, name, Origin::Function(name));
                    0
                }
                None => continue,
            };
            self.hold(declared, name, origin);
        }
    }

    /// The block that declares the `name` that `block` sees.
    fn block_of(&self, name: &'c str, mut block: usize) -> Option<usize> {
        loop {
            if self.locals.contains_key(&(block, name)) {
                return Some(block);
            }
            if block == 0 {
                return None;
            }
            block = self.blocks[block];
        }
    }

    /// The line of [`GIVEN_ITSELF`], when the module surely is one function or
    /// class.
    fn itself_line(&self) -> Option<String> {
        let mut found: Option<String> = None;
        for &way in &self.itself {
            let line = match way {
                Whole::Written(own, name) if self.itself.len() == 1 => {
                    format!("expr\t{own}\t{name}")
                }
                Whole::Named(name, block) => {
                    let mut lines = self.lines(Origin::Local(name, block)).into_iter();
                    match (lines.next(), lines.next()) {
                        (Some(line), None)
                            if line.starts_with("def\t") || line.starts_with("class\t") =>
                        {
                            line
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            };
            if found.as_ref().is_some_and(|other| *other != line) {
                return None;
            }
            found = Some(line);
        }
        found
    }

    /// The lines of the row of a name that is `origin`.
    fn lines(&self, origin: Origin<'c>) -> BTreeSet<String> {
        let other = || BTreeSet::from(["other".to_string()]);
        let mut lines = BTreeSet::new();
        // `const a = b; export { a }`: a few steps are enough.
        let mut origins = vec![(origin, 0)];
        while let Some((origin, steps)) = origins.pop() {
            let line = match origin {
                Origin::Local(name, block) => match self.block_of(name, block) {
                    Some(block) if steps < 4 => {
                        let ways = &self.locals[&(block, name)];
                        if ways.is_empty() {
                            return other();
                        }
                        origins.extend(ways.iter().map(|way| (*way, steps + 1)));
                        continue;
                    }
                    // Declared in a block, which a script can see outside it.
                    None if self.functions.contains(name) => format!("def\t{name}"),
                    _ => return other(),
                },
                Origin::Member(holder, member, block) => {
                    let ways = self
                        .block_of(holder, block)
                        .map(|block| self.locals[&(block, holder)].as_slice())
                        .unwrap_or_default();
                    if ways.is_empty() {
                        return other();
                    }
                    for way in ways {
                        let Origin::Module(module) = *way else {
                            return other();
                        };
                        origins.push((Origin::From(module, member), steps));
                    }
                    continue;
                }
                Origin::Function(name) => format!("def\t{name}"),
                Origin::Class(name) => format!("class\t{name}"),
                // A declared function of the name keeps its row (0802).
                Origin::Exported(name) if !self.functions.contains(name) => format!("def\t{name}"),
                Origin::From(module, member) => format!("from\t{module}\t{member}"),
                Origin::Module(module) => format!("mod\t{module}"),
                Origin::Space(name) => format!("space\t{name}"),
                Origin::Exported(_) | Origin::Other => return other(),
            };
            lines.insert(line);
            if lines.len() > MAX_WAYS {
                return other();
            }
        }
        lines
    }
}

/// The function that a script gives out as itself (0814): the last one that is
/// written as `module.exports = ..`, unless another value surely replaces it.
pub(crate) fn module_function<'t>(root: Node<'t>, content: &str) -> Option<Node<'t>> {
    if !content.contains("module.exports") {
        return None;
    }
    let written = script_of(root, content).written?;
    function_value(root.descendant_for_byte_range(written.start, written.end)?)
}

fn script_of<'c>(root: Node, content: &'c str) -> Script<'c> {
    let mut read = Script {
        blocks: vec![0],
        ..Script::default()
    };
    // In the order of the text, without the bodies of functions and classes.
    // With each node, whether it is in a branch, and its block.
    let mut nodes = vec![(root, false, 0usize)];
    while let Some((node, branch, block)) = nodes.pop() {
        let inside = |branch: bool, block: usize| {
            let parts = parts(node).into_iter().rev();
            parts.map(move |part| (part, branch, block))
        };
        match node.kind() {
            "program" | "finally_clause" | "labeled_statement" => {
                nodes.extend(inside(branch, block));
            }
            "statement_block" | "switch_body" => {
                read.blocks.push(block);
                nodes.extend(inside(branch, read.blocks.len() - 1));
            }
            "catch_clause" => {
                read.blocks.push(block);
                let block = read.blocks.len() - 1;
                if let Some(name) = node.child_by_field_name("parameter") {
                    read.declare_others(block, name, content);
                }
                nodes.extend(
                    node.child_by_field_name("body")
                        .map(|body| (body, true, block)),
                );
            }
            "if_statement" | "else_clause" | "switch_statement" | "switch_case"
            | "switch_default" | "do_statement" | "while_statement" => {
                nodes.extend(inside(true, block));
            }
            // The first statement surely runs, the rest perhaps never.
            "for_statement" => {
                read.blocks.push(block);
                let block = read.blocks.len() - 1;
                let first = node
                    .child_by_field_name("initializer")
                    .map(|part| part.id());
                let parts = parts(node).into_iter().rev();
                nodes.extend(parts.map(|part| (part, branch || Some(part.id()) != first, block)));
            }
            "for_in_statement" => {
                read.blocks.push(block);
                let inner = read.blocks.len() - 1;
                if let Some(left) = node.child_by_field_name("left") {
                    let kind = node.child_by_field_name("kind");
                    match kind.map(|kind| text(kind, content)) {
                        Some("var") => read.declare_others(0, left, content),
                        Some(_) => read.declare_others(inner, left, content),
                        None => assigned_others(left, content, block, &mut read),
                    }
                }
                if let Some(right) = node.child_by_field_name("right") {
                    assignments(right, content, block, &mut read);
                }
                nodes.extend(
                    node.child_by_field_name("body")
                        .map(|body| (body, true, inner)),
                );
            }
            "try_statement" => {
                let ways = ways_of_try(node, branch).into_iter();
                nodes.extend(ways.map(|(part, branch)| (part, branch, block)));
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    read.declare(block, name, Origin::Function(name));
                }
            }
            "class_declaration" | "abstract_class_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    read.declare(block, name, Origin::Class(name));
                }
            }
            "enum_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    read.declare(block, text(name, content), Origin::Other);
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                declarations(node, content, (branch, block), &mut read);
                assignments(node, content, block, &mut read);
            }
            "expression_statement" => {
                for (assignment, branch) in statement_assignments(node, branch) {
                    common_assignment(assignment, content, (branch, block), &mut read);
                }
                assignments(node, content, block, &mut read);
            }
            "import_statement" => imports(node, content, &mut read),
            "export_statement" => export(node, content, &mut read),
            // A condition or another expression.
            _ => assignments(node, content, block, &mut read),
        }
    }
    read
}

/// Returns the line of [`GIVEN_ITSELF`], and adds to `members` what goes into
/// the rows of [`GIVEN_MEMBER`].
fn read_script<'c>(
    root: Node,
    content: &'c str,
    given: &mut Given,
    members: &mut Vec<(String, String)>,
    above: &mut Vec<(&'c str, String)>,
) -> Option<String> {
    let mut read = script_of(root, content);
    read.assign();

    for space in namespaces::script_namespaces(root, content) {
        // Also a name that an import gives.
        if read.locals.contains_key(&(0, space.name)) {
            continue;
        }
        read.declare(0, space.name, Origin::Space(space.name));
        if space.exported {
            let origin = Origin::Local(space.name, 0);
            read.exports.push((space.name, origin));
        }
        members.extend(space.functions.into_iter().map(|function| {
            let member = format!("{}.{function}", space.name);
            (member, format!("def\t{function}"))
        }));
    }

    let once = |name: &'c str| {
        read.locals
            .get(&(0, name))
            .is_some_and(|ways| ways.len() == 1)
    };
    for class in constructors::script_bases(root, content) {
        if !once(class.name) || !once(class.base) {
            continue;
        }
        let base = read.lines(Origin::Local(class.base, 0));
        let base: Vec<&str> = base.iter().map(String::as_str).collect();
        if let [line] = base[..] {
            let mut lines = String::new();
            if !class.holds.is_empty() {
                let holds: Vec<&str> = class.holds.into_iter().collect();
                lines = format!("holds\t{}\n", holds.join("\t"));
            }
            lines.push_str(line);
            above.push((class.name, lines));
        }
    }

    for member in member_values(root, content) {
        // Declared once in the file itself, also by an import.
        let ways = read.locals.get(&(0, member.value));
        if ways.is_none_or(|ways| ways.len() != 1) {
            continue;
        }
        let mut lines = read.lines(Origin::Local(member.value, 0)).into_iter();
        if let (Some(line), None) = (lines.next(), lines.next())
            && line != "other"
            && !line.starts_with("space\t")
        {
            members.push((format!("{}.{}", member.owner, member.name), line));
        }
    }

    for &(name, origin) in read.exports.iter().chain(&read.common) {
        given
            .entry(name.to_string())
            .or_default()
            .extend(read.lines(origin));
    }
    // Where one branch gives a name and another a whole module, it is either.
    let names: BTreeSet<&str> = read.common.iter().map(|(name, _)| *name).collect();
    for name in names {
        let sure = read.sure.get(name).copied().unwrap_or(0);
        // Only what came later can take the place of a name that is sure.
        for modules in [&read.common_whole, &read.common_spread] {
            let later = &modules[modules.partition_point(|(_, step)| *step < sure)..];
            if later.len() > MAX_LATER {
                add(given, name, "other".to_string());
                continue;
            }
            for (module, _) in later {
                add(given, name, format!("from\t{module}\t{name}"));
            }
        }
        if read.unknown.is_some_and(|step| step >= sure) {
            add(given, name, "other".to_string());
        }
    }
    for module in &read.stars {
        add(given, "*", module.to_string());
    }
    // In some branch the whole is a value that nothing tells: then no name of a
    // module is sure.
    if read.unknown.is_none() {
        for (module, _) in read.common_spread.iter().chain(&read.common_whole) {
            add(given, "*", module.to_string());
        }
    }
    read.itself_line()
}

/// All that the expressions of `node` assign to names, outside functions and
/// classes: one more thing that each can be.
fn assignments<'c>(node: Node, content: &'c str, block: usize, read: &mut Script<'c>) {
    let mut nodes = vec![node];
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "function_expression"
            | "function_declaration"
            | "generator_function"
            | "generator_function_declaration"
            | "arrow_function"
            | "method_definition"
            | "class"
            | "class_declaration"
            | "abstract_class_declaration"
            // A namespace has its own names.
            | "internal_module"
            | "module" => continue,
            // `a = b = value` gives both the value.
            "assignment_expression" => {
                let mut value = node;
                let mut names = Vec::new();
                while value.kind() == "assignment_expression"
                    && let Some(left) = value.child_by_field_name("left")
                    && let Some(right) = value.child_by_field_name("right")
                {
                    if left.kind() == "identifier" {
                        names.push(text(left, content));
                    } else {
                        assigned_others(left, content, block, read);
                        nodes.push(left);
                    }
                    value = unwrapped(right);
                }
                // To look for each of many names in the value takes too long.
                let many = names.len() > MAX_WAYS;
                for name in names {
                    if many {
                        read.assigned.push((block, name, Origin::Other));
                    } else {
                        reassign(name, value, content, block, read);
                    }
                }
                nodes.push(value);
                continue;
            }
            "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left") {
                    assigned_others(left, content, block, read);
                }
            }
            "update_expression" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    assigned_others(argument, content, block, read);
                }
            }
            _ => {}
        }
        nodes.extend(parts(node));
    }
}

/// The names of `target` get values that nothing tells.
fn assigned_others<'c>(target: Node, content: &'c str, block: usize, read: &mut Script<'c>) {
    for name in pattern_names(target, content) {
        read.assigned.push((block, name, Origin::Other));
    }
}

/// `name = value`, also `name = x ? value : value`.
fn reassign<'c>(name: &'c str, value: Node, content: &'c str, block: usize, read: &mut Script<'c>) {
    // With each whether it stands in a chain that has the name: its parts are
    // not searched for the name again, a chain can be long.
    let mut values = vec![(value, false)];
    while let Some((value, chain)) = values.pop() {
        let value = unwrapped(value);
        match value.kind() {
            "ternary_expression" => {
                let ways = ["consequence", "alternative"];
                let ways = ways.iter().filter_map(|way| value.child_by_field_name(way));
                values.extend(ways.map(|way| (way, chain)));
            }
            // `f = f || value`
            "binary_expression"
                if value
                    .child_by_field_name("operator")
                    .is_some_and(|operator| matches!(operator.kind(), "||" | "??" | "&&"))
                    && (chain || uses_name(value, name, content)) =>
            {
                values.extend(parts(value).into_iter().map(|part| (part, true)));
            }
            // `f = wrap(f)` is still `f`, `f = () => f()` is not.
            _ if function_value(value).is_none() && uses_name(value, name, content) => {}
            _ => {
                let origin = origin_of(value, content, block);
                read.assigned.push((block, name, origin));
            }
        }
    }
}

/// The value of a variable, a property or an export.
fn origin_of<'c>(value: Node, content: &'c str, block: usize) -> Origin<'c> {
    if let Some(module) = loaded(value, content) {
        return Origin::Module(module);
    }
    let value = unwrapped(value);
    match value.kind() {
        "identifier" => Origin::Local(text(value, content), block),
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
                    Origin::Member(text(object, content), member, block)
                }
                None => Origin::Other,
            }
        }
        _ => Origin::Other,
    }
}

/// `const a = .., { b } = require(..)`
fn declarations<'c>(
    node: Node,
    content: &'c str,
    (branch, block): (bool, usize),
    read: &mut Script<'c>,
) {
    // `var` belongs to the file, `const` and `let` to their block.
    let home = if node.kind() == "variable_declaration" {
        0
    } else {
        block
    };
    for declarator in parts(node) {
        let Some(name) = declarator.child_by_field_name("name") else {
            continue;
        };
        let value = declarator.child_by_field_name("value").map(unwrapped);
        match name.kind() {
            "identifier" => {
                let name = text(name, content);
                match value {
                    // `var a = exports.a = function ..` is the function of `a`.
                    Some(mut value) if value.kind() == "assignment_expression" => {
                        common_assignment(value, content, (branch, block), read);
                        while value.kind() == "assignment_expression"
                            && let Some(right) = value.child_by_field_name("right")
                        {
                            value = right;
                        }
                        let origin = match function_value(value) {
                            Some(_) => Origin::Function(name),
                            None => origin_of(value, content, block),
                        };
                        read.hold(home, name, origin);
                    }
                    Some(value) => {
                        let origin = match function_value(value) {
                            Some(_) => Origin::Function(name),
                            None => origin_of(value, content, block),
                        };
                        read.declare(home, name, origin);
                    }
                    None => {
                        read.locals.entry((home, name)).or_default();
                    }
                }
            }
            "object_pattern" => {
                let holder = value.map(|value| origin_of(value, content, block));
                for property in parts(name) {
                    let Some((member, bound)) = taken_property(property, content) else {
                        read.declare_others(home, property, content);
                        continue;
                    };
                    let origin = match holder {
                        Some(Origin::Module(module)) => Origin::From(module, member),
                        Some(Origin::Local(holder, block)) => Origin::Member(holder, member, block),
                        _ => Origin::Other,
                    };
                    read.declare(home, bound, origin);
                }
            }
            _ => read.declare_others(home, name, content),
        }
    }
}

/// `import type { T } from ..` or the `type T` of `import { type T, f }` gives
/// no value.
fn is_type(node: Node) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| child.kind() == "type")
}

fn imports<'c>(node: Node, content: &'c str, read: &mut Script<'c>) {
    if is_type(node) {
        return;
    }
    let source = node
        .child_by_field_name("source")
        .and_then(|source| string_of(source, content));
    for clause in parts(node) {
        if clause.kind() == "import_require_clause"
            && let Some(name) = clause.named_child(0)
            && let Some(source) = clause.child_by_field_name("source")
            && let Some(module) = string_of(source, content)
        {
            read.declare(0, text(name, content), Origin::Module(module));
        }
        let (true, Some(module)) = (clause.kind() == "import_clause", source) else {
            continue;
        };
        for part in parts(clause) {
            match part.kind() {
                "identifier" => {
                    read.declare(0, text(part, content), Origin::From(module, "default"));
                }
                "namespace_import" => {
                    if let Some(name) = parts(part).first().copied() {
                        read.declare(0, text(name, content), Origin::Module(module));
                    }
                }
                "named_imports" => {
                    for specifier in parts(part) {
                        let Some(name) = specifier.child_by_field_name("name") else {
                            continue;
                        };
                        if is_type(specifier) {
                            continue;
                        }
                        let bound = specifier.child_by_field_name("alias").unwrap_or(name);
                        let origin = Origin::From(module, text(name, content));
                        read.declare(0, text(bound, content), origin);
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
                    read.declare(0, name, Origin::Function(name));
                    let exported = if default { "default" } else { name };
                    read.exports.push((exported, Origin::Local(name, 0)));
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                declarations(declaration, content, (false, 0), read);
                assignments(declaration, content, 0, read);
                for declarator in parts(declaration) {
                    if let Some(name) = declarator.child_by_field_name("name")
                        && name.kind() == "identifier"
                    {
                        let name = text(name, content);
                        read.exports.push((name, Origin::Local(name, 0)));
                    }
                }
            }
            "class_declaration" | "abstract_class_declaration" => {
                if let Some(name) = declaration.child_by_field_name("name") {
                    let name = text(name, content);
                    read.declare(0, name, Origin::Class(name));
                    let exported = if default { "default" } else { name };
                    read.exports.push((exported, Origin::Local(name, 0)));
                }
            }
            // A type or an overload is no value of its own.
            "enum_declaration" => {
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
                None => origin_of(value, content, 0),
            };
            read.exports.push(("default", origin));
            assignments(value, content, 0, read);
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
                    if is_type(specifier) {
                        continue;
                    }
                    let name = text(name, content);
                    let exported = specifier
                        .child_by_field_name("alias")
                        .map_or(name, |alias| text(alias, content));
                    let origin = match source {
                        Some(module) => Origin::From(module, name),
                        None => Origin::Local(name, 0),
                    };
                    read.exports.push((exported, origin));
                }
            }
            "namespace_export" => {
                if let Some(name) = parts(*child).first().copied() {
                    // `export * as name from` gives the module itself (0900).
                    let origin = source.map_or(Origin::Other, Origin::Module);
                    read.exports.push((text(name, content), origin));
                }
            }
            "*" => read.stars.extend(source),
            _ => {}
        }
    }
}

/// The assignments of a statement in the order of the text, each with whether
/// it perhaps never runs: `a = 1, x && (b = 2)`.
fn statement_assignments(statement: Node<'_>, branch: bool) -> Vec<(Node<'_>, bool)> {
    let mut found = Vec::new();
    let mut nodes: Vec<(Node, bool)> = parts(statement)
        .into_iter()
        .map(|part| (part, branch))
        .collect();
    while let Some((node, branch)) = nodes.pop() {
        let node = unwrapped(node);
        match node.kind() {
            "assignment_expression" => found.push((node, branch)),
            "sequence_expression" => {
                nodes.extend(parts(node).into_iter().rev().map(|part| (part, branch)));
            }
            // The first part surely runs, the others perhaps.
            "binary_expression" | "ternary_expression" => {
                let parts = parts(node).into_iter().enumerate();
                let parts: Vec<_> = parts.map(|(i, part)| (part, branch || i > 0)).collect();
                nodes.extend(parts.into_iter().rev());
            }
            _ => {}
        }
    }
    found
}

/// What `module.exports = value` can put there.
enum Way<'t> {
    /// The object that it was.
    Kept,
    /// That object, with what this value has.
    Added(Node<'t>),
    Value(Node<'t>),
}

/// The ways of `module.exports = value`: both of `x ? value : module.exports`,
/// and `module.exports` with more for `Object.assign(module.exports, ..)`.
fn export_ways<'t>(value: Node<'t>, content: &str) -> Vec<Way<'t>> {
    let itself = |node: Node| {
        let name = text(unwrapped(node), content);
        name == "module.exports" || name.starts_with("module.exports.")
    };
    let mut ways = Vec::new();
    let mut nodes = vec![value];
    while let Some(node) = nodes.pop() {
        let node = unwrapped(node);
        let field = |name| node.child_by_field_name(name);
        match node.kind() {
            // Also `module.exports.default`, which this file does not replace.
            "member_expression" if itself(node) => ways.push(Way::Kept),
            "ternary_expression" => {
                nodes.extend(
                    [field("alternative"), field("consequence")]
                        .into_iter()
                        .flatten(),
                );
            }
            "binary_expression" => match field("operator").map(|operator| operator.kind()) {
                Some("||" | "??") => {
                    nodes.extend([field("right"), field("left")].into_iter().flatten());
                }
                // Without the right value it is one that has no functions.
                Some("&&") => nodes.extend(field("right")),
                _ => ways.push(Way::Value(node)),
            },
            "call_expression" => {
                let assign = field("function")
                    .is_some_and(|called| text(called, content) == "Object.assign");
                let arguments = field("arguments").filter(|_| assign).map(parts);
                match arguments.as_deref().and_then(<[Node]>::split_first) {
                    Some((target, more)) if itself(*target) => {
                        ways.push(Way::Kept);
                        ways.extend(more.iter().map(|value| Way::Added(unwrapped(*value))));
                    }
                    _ => ways.push(Way::Value(node)),
                }
            }
            _ => ways.push(Way::Value(node)),
        }
    }
    ways
}

/// Whether `module.exports = value` leaves the module what it was: also
/// `Object.assign(module.exports, ..)` and `module.exports || {}`.
fn keeps_module(value: Node, content: &str) -> bool {
    let node = unwrapped(value);
    let field = |name| node.child_by_field_name(name);
    match node.kind() {
        "member_expression" => text(node, content) == "module.exports",
        "binary_expression" => {
            field("operator").is_some_and(|operator| matches!(operator.kind(), "||" | "??"))
                && field("left").is_some_and(|left| keeps_module(left, content))
        }
        "call_expression" => {
            field("function").is_some_and(|called| text(called, content) == "Object.assign")
                && field("arguments")
                    .and_then(|arguments| parts(arguments).first().copied())
                    .is_some_and(|target| keeps_module(target, content))
        }
        _ => false,
    }
}

/// What `module.exports = value` makes the module itself; `targets` are those of
/// the chain that it ends.
fn whole_of<'c>(
    value: Node,
    targets: &[(&'c str, Node)],
    content: &'c str,
    block: usize,
) -> Whole<'c> {
    if let Some(function) = function_value(value) {
        let own = function
            .child_by_field_name("name")
            .map_or("", |name| text(name, content));
        let name = targets.last().and_then(|(target, _)| {
            target
                .strip_prefix("module.exports.")
                .or_else(|| target.strip_prefix("exports."))
        });
        Whole::Written(own, name.unwrap_or_default())
    } else if value.kind() == "identifier" {
        Whole::Named(text(value, content), block)
    } else {
        Whole::Other
    }
}

/// `module.exports = ..`, `module.exports.a = ..` and `exports.a = ..`, also in
/// a chain.
fn common_assignment<'c>(
    node: Node,
    content: &'c str,
    (branch, block): (bool, usize),
    read: &mut Script<'c>,
) {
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
            let ways = export_ways(inner, content);
            let same = keeps_module(inner, content);
            let ways = if branch {
                ways
            } else {
                let before = (std::mem::take(&mut read.itself), read.written.take());
                read.forget();
                if same {
                    (read.itself, read.written) = before;
                }
                // `exports = module.exports = ..` keeps them one.
                read.replaced = !targets.iter().any(|(target, _)| *target == "exports");
                vec![Way::Value(inner)]
            };
            if !same {
                read.itself.push(whole_of(inner, &targets, content, block));
            }
            if let Some(function) = function_value(inner) {
                read.written = Some(function.byte_range());
            }
            for way in ways {
                match way {
                    Way::Kept => {}
                    Way::Added(more) if more.kind() == "object" => {
                        object_exports(more, content, (branch, block), read);
                    }
                    Way::Added(more) => {
                        if let Some(module) = loaded(more, content) {
                            read.common_spread.push((module, read.steps));
                        }
                    }
                    Way::Value(value) => {
                        read.maybe_replaced |= branch;
                        if value.kind() == "object" {
                            object_exports(value, content, (branch, block), read);
                        } else if let Some(module) = loaded(value, content) {
                            read.common_whole.push((module, read.steps));
                        } else {
                            read.unknown = Some(read.steps);
                        }
                    }
                }
            }
        } else if branch {
            // It is `exports` again or the other object.
            read.maybe_replaced |= read.replaced;
            if read.replaced {
                read.unknown = Some(read.steps);
            }
            read.replaced = false;
            read.itself.push(Whole::Other);
        } else if read.replaced || read.maybe_replaced {
            read.forget();
            read.replaced = false;
        }
    }
    for (target, right) in targets {
        let (name, branch) = match target.strip_prefix("module.exports.") {
            Some(name) => (name, branch),
            None => match target.strip_prefix("exports.") {
                Some(name) if !read.replaced => (name, branch || read.maybe_replaced),
                _ => continue,
            },
        };
        if name.contains(['.', '[']) {
            continue;
        }
        let origin = match function_value(right) {
            Some(_) => Origin::Exported(name),
            None => origin_of(right, content, block),
        };
        read.give(name, origin, branch);
    }
}

/// `module.exports = { a, b: c, ...require('./d') }`
fn object_exports<'c>(
    object: Node,
    content: &'c str,
    (branch, block): (bool, usize),
    read: &mut Script<'c>,
) {
    // A later property goes before an earlier spread, and the other way round.
    let property_of = |name: &'c str, origin: Origin<'c>, read: &mut Script<'c>| {
        read.steps += 1;
        if !branch {
            read.sure.insert(name, read.steps);
        }
        read.common.push((name, origin));
    };
    for property in parts(object) {
        match property.kind() {
            "shorthand_property_identifier" => {
                let name = text(property, content);
                property_of(name, Origin::Local(name, block), read);
            }
            "pair" => {
                if let Some(key) = property.child_by_field_name("key")
                    && let Some(value) = property.child_by_field_name("value")
                {
                    let key = string_of(key, content).unwrap_or_else(|| text(key, content));
                    property_of(key, origin_of(value, content, block), read);
                }
            }
            "method_definition" => {
                if let Some(name) = property.child_by_field_name("name") {
                    property_of(text(name, content), Origin::Other, read);
                }
            }
            "spread_element" => {
                if let Some(module) = parts(property)
                    .first()
                    .and_then(|value| loaded(*value, content))
                {
                    read.common_spread.push((module, read.steps));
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
            .filter(|row| row.bound_name.starts_with(GIVEN_NAME))
            .map(|row| {
                let lines = row.source_path.replace('\t', " ").replace('\n', "|");
                format!("{}={lines}", &row.bound_name[GIVEN_NAME.len()..])
            })
            .collect()
    }

    /// The rows of `m.ts` whose name starts with `prefix`.
    fn starting(prefix: &str, content: &str) -> Vec<String> {
        let language =
            crate::index::languages::typescript::select_ts_language(Some(Path::new("m.ts")));
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = crate::index::syntax_tree::parse(&mut parser, content).unwrap();
        rows(false, tree.root_node(), content)
            .into_iter()
            .filter_map(|row| {
                let name = row.bound_name.strip_prefix(prefix)?;
                let lines = row.source_path.replace('\t', " ").replace('\n', "|");
                Some(format!("{name}={lines}"))
            })
            .collect()
    }

    #[test]
    fn a_namespace_gives_the_functions_that_it_exports() {
        let content = "\
export namespace errors {
  export function make(m: string): void;
  export function make(m: any) {}
  export const text = (m: string) => m;
  export async function later() {}
  export let loose = () => 1;
  export const value = 1;
  function hidden() {}
  export class Kit {}
}
namespace inner {
  export function own() {}
}
";
        assert_eq!(given("m.ts", content), ["errors=space errors"], "{content}");
        let mut members = starting(GIVEN_MEMBER, content);
        members.sort();
        assert_eq!(
            members,
            [
                "errors.later=def later",
                "errors.make=def make",
                "errors.text=def text",
                "inner.own=def own",
            ]
        );
        assert_eq!(
            given(
                "m.ts",
                "namespace a {}\nexport { a as b };\nexport default a;\n"
            ),
            ["b=space a", "default=space a"]
        );
    }

    #[test]
    fn a_namespace_function_that_is_not_sure_has_no_row() {
        let space = "export namespace ns { export function f() {} }\n";
        assert_eq!(starting(GIVEN_MEMBER, space), ["ns.f=def f"]);
        for more in [
            // Another function of the name: the file has one row for both.
            "function f() {}",
            "const f = () => 1;",
            "namespace other { export function f() {} }",
            "function g() { const f = function () {}; }",
            "exports.f = function () {};",
            // The namespace or the name is written again.
            "namespace ns {}",
            "declare namespace ns {}",
            "class ns {}",
            "function ns() {}",
            "enum ns { A }",
            "const ns = 1;",
            "import { ns } from './x';",
            "ns = other;",
            "ns.f = other;",
            "ns['f'] = other;",
            "ns[key] = other;",
            "Object.assign(ns, other);",
        ] {
            let content = format!("{space}{more}\n");
            assert!(starting(GIVEN_MEMBER, &content).is_empty(), "{content}");
        }
        for content in [
            "declare namespace ns { export function f(): void; }",
            "export namespace a.b { export function f() {} }",
            "namespace a { export namespace b { export function f() {} } }",
            "namespace ns { export import f = other.f; }",
            "namespace ns { export function f() {} const f = 1; }",
            "namespace ns { export function f() {} f = other; }",
        ] {
            assert!(starting(GIVEN_MEMBER, content).is_empty(), "{content}");
        }
    }

    #[test]
    fn a_name_on_the_prototype_is_held_by_the_class() {
        let class = "import { Base } from './base';\nclass Kit extends Base { own() {} }\n";
        for (more, holds) in [
            ("Kit.prototype.run = other;", "holds own run"),
            ("(Kit.prototype as any).run = other;", "holds own run"),
            ("Kit.prototype['run'] = () => 1;", "holds own run"),
            ("const p = Kit.prototype;\np.run = other;", "holds own run"),
            (
                "Object.defineProperty(Kit.prototype, 'run', { value: other });",
                "holds own run",
            ),
            ("if (x) { Kit.prototype.run = other; }", "holds own run"),
            ("function f() { Kit.prototype.run = other; }", "holds own"),
            ("Other.prototype.run = other;", "holds own"),
        ] {
            let content = format!("{class}{more}\n");
            let expected = format!("Kit={holds}|from ./base Base");
            assert_eq!(starting(GIVEN_ABOVE, &content), [expected], "{content}");
        }
        for more in [
            "Kit.prototype = other;",
            "Object.assign(Kit.prototype, mixin);",
            "Kit.prototype[key] = other;",
            "Object.defineProperties(Kit.prototype, all);",
        ] {
            let content = format!("{class}{more}\n");
            assert!(starting(GIVEN_ABOVE, &content).is_empty(), "{content}");
        }
    }

    /// The rows of `m.ts` for a written type only.
    fn typed(content: &str) -> Vec<String> {
        let language =
            crate::index::languages::typescript::select_ts_language(Some(Path::new("m.ts")));
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = crate::index::syntax_tree::parse(&mut parser, content).unwrap();
        rows(false, tree.root_node(), content)
            .into_iter()
            .filter(|row| row.bound_name.starts_with(GIVEN_TYPE))
            .map(|row| {
                let line = row.source_path.replace('\t', " ");
                format!("{}={line}", &row.bound_name[GIVEN_TYPE.len()..])
            })
            .collect()
    }

    #[test]
    fn a_script_gives_what_only_a_written_type_takes() {
        for (content, expected) in [
            ("export interface I { run(): void }", vec!["I=I"]),
            (
                "export default interface I { run(): void }",
                vec!["default=I"],
            ),
            (
                "interface I { run(): void }\nexport { I as J };",
                vec!["J=I"],
            ),
            (
                "interface I { run(): void }\nexport default I;",
                vec!["default=I"],
            ),
            ("export interface I { a: string }", vec![]),
            ("class K {}\nexport type { K as L };", vec!["L=K"]),
            ("class K {}\nexport { type K };", vec!["K=K"]),
            ("class K {}\nexport { K };", vec![]),
            ("export type { a as b } from './a';", vec!["b=from ./a a"]),
            ("export { type a, c } from './a';", vec!["a=from ./a a"]),
            (
                "import type { a as b } from './a';\nexport { b };",
                vec!["b=from ./a a"],
            ),
            (
                "import { type a } from './a';\nexport { a };",
                vec!["a=from ./a a"],
            ),
            (
                "import type a from './a';\nexport { a };",
                vec!["a=from ./a default"],
            ),
            (
                "import { a } from './a';\nexport type { a };",
                vec!["a=from ./a a"],
            ),
            ("import { a } from './a';\nexport { a };", vec![]),
        ] {
            assert_eq!(typed(content), expected, "{content}");
        }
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
                "Box=class Box",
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
                "ns=mod ./ns",
                "run=def run",
                "two=def two",
                "value=other",
            ]
        );
    }

    #[test]
    fn a_type_given_as_a_name_gives_nothing() {
        let content = "export type * as kinds from './kinds';\n";
        assert!(given("m.ts", content).is_empty(), "{content}");
    }

    #[test]
    fn a_type_import_and_a_new_value_of_an_exported_function() {
        assert_eq!(
            given(
                "m.ts",
                "import type { T } from './t';\nexport { T };\nexport function run() {}\nrun = make();\n"
            ),
            ["T=other", "run=other"]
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
                "f=def f|from ./y f",
                "g=def f|from ./y g",
                "h=from ./y h|other",
                "kept=other",
                "late=def late",
                "x=from ./x x|from ./y x",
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
            // One of the two values is what the name was.
            (
                "def f(): pass\nf = a.f if X else f\n",
                vec!["f=attr a f|def f"],
            ),
            (
                "def f(): pass\nf = f if X else a.f\n",
                vec!["f=attr a f|def f"],
            ),
            (
                "def f(): pass\nf = a.f if X else wrap(f)\n",
                vec!["f=attr a f|def f"],
            ),
            (
                "def f(): pass\nwith contextlib.suppress(ImportError):\n    from .b import f\n",
                vec!["f=def f|from .b f"],
            ),
            (
                "def f(): pass\nwith open(suppress) as x:\n    from .b import f\n",
                vec!["f=from .b f", "x=other"],
            ),
            (
                "try:\n    from .b import f\nfinally:\n    from .c import f\n",
                vec!["f=from .c f"],
            ),
            (
                "def f(): pass\nmatch x:\n    case f: pass\n",
                vec!["f=def f|other"],
            ),
            ("def f(): pass\nf += 1\n", vec!["f=def f|other"]),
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
            // A `var` in two branches, and a `const` of a block of its own.
            (
                "if (x) { var i = require('./a'); } else { var i = require('./b'); }\nexports.f = i.f;",
                vec!["f=from ./a f|from ./b f"],
            ),
            (
                "const f = require('./a').f;\nif (x) { const f = require('./b').f; f(); }\nmodule.exports = { f };",
                vec!["f=from ./a f"],
            ),
            (
                "if (x) { const a = require('./a'); { module.exports = { f: a.f }; } }",
                vec!["f=from ./a f"],
            ),
            (
                "if (x) { function f() {} }\nexports.f = f;",
                vec!["f=def f"],
            ),
            (
                "let f;\nf = require('./a').f;\nexports.f = f;",
                vec!["f=from ./a f"],
            ),
            (
                "let f = require('./a').f;\nif (x) f = require('./b').f;\nexports.f = f;",
                vec!["f=from ./a f|from ./b f"],
            ),
            (
                "function f() {}\nf = wrap(f);\nexports.f = f;\nlet g;\nexports.g = g;",
                vec!["f=def f", "g=other"],
            ),
            (
                "switch (x) { case 1: exports.f = require('./a').f; break; default: exports.f = require('./b').f; }",
                vec!["f=from ./a f|from ./b f"],
            ),
            // Every way to assign a name counts.
            (
                "let i = require('./a');\ni = x ? require('./b') : i;\nexports.f = i.f;",
                vec!["f=from ./a f|from ./b f"],
            ),
            (
                "let f = require('./a').f, g = f;\nf = g = require('./b').f;\nexports.f = f;\nexports.g = g;",
                vec!["f=from ./a f|from ./b f", "g=from ./a f|from ./b f"],
            ),
            (
                "let f = require('./a').f;\n({ f } = require('./b'));\nexports.f = f;",
                vec!["f=other"],
            ),
            (
                "let f = require('./a').f;\nf = f || require('./b').f;\nexports.f = f;",
                vec!["f=from ./a f|from ./b f"],
            ),
            (
                "let f = require('./a').f;\nf ||= make();\nexports.f = f;",
                vec!["f=other"],
            ),
            (
                "let f = require('./a').f;\nif ((f = make())) {}\nexports.f = f;",
                vec!["f=other"],
            ),
            (
                "let f = require('./a').f;\nx && (f = require('./b').f);\nexports.f = f;",
                vec!["f=from ./a f|from ./b f"],
            ),
            (
                "f = make();\nvar f = require('./a').f;\nexports.f = f;",
                vec!["f=other"],
            ),
            (
                "if (x) { function f() {} }\nif (y) { f = make(); }\nexports.f = f;",
                vec!["f=other"],
            ),
            // A chain of values, also in brackets.
            (
                "let f = require('./a').f;\nf = f || (require('./b').f || require('./c').f);\nexports.f = f;",
                vec!["f=from ./a f|from ./b f|from ./c f"],
            ),
            // The names of a loop, a `catch` and a pattern are their own.
            (
                "const f = require('./a').f;\nfor (const f of list) { exports.f = f; }",
                vec!["f=other"],
            ),
            (
                "let f = require('./a').f;\nfor (f of list) {}\nexports.f = f;",
                vec!["f=other"],
            ),
            (
                "const f = require('./a').f;\nfor (let f = 0; f < 3; f++) { exports.f = f; }\nexports.g = f;",
                vec!["f=other", "g=from ./a f"],
            ),
            (
                "const f = require('./a').f;\ntry { run(); } catch (f) { exports.f = f; }",
                vec!["f=other"],
            ),
            (
                "const f = require('./a').f;\n{ const [f] = list; exports.f = f; }",
                vec!["f=other"],
            ),
            (
                "const f = require('./a').f;\n{ const { a: { f } } = list; exports.f = f; }",
                vec!["f=other"],
            ),
            // `module.exports = exports` in a branch.
            (
                "module.exports = { a: require('./a').a };\nif (x) { module.exports = exports; }\nexports.f = require('./b').f;",
                vec!["a=from ./a a|other", "f=from ./b f|other"],
            ),
            (
                "module.exports = require('./a');\nif (x) { module.exports = make(); }",
                vec![],
            ),
            // `module.exports` that nothing tells, in a branch.
            (
                "function f() {}\nexports.f = f;\nif (x) { module.exports = make(); }",
                vec!["f=def f|other"],
            ),
            (
                "function f() {}\nif (x) { module.exports = make(); }\nmodule.exports = { f };",
                vec!["f=def f"],
            ),
            (
                "function f() {}\nif (x) { module.exports = { f }; }\nexports.f = require('./b').f;",
                vec!["f=def f|from ./b f"],
            ),
            // The whole that nothing tells, and another one in a branch.
            (
                "module.exports = make();\nif (x) { module.exports = require('./a'); }",
                vec![],
            ),
            (
                "function f() {}\nmodule.exports = make();\nif (x) { module.exports = { f }; }",
                vec!["f=def f|other"],
            ),
            (
                "function f() {}\nmodule.exports = make();\nmodule.exports.f = f;",
                vec!["f=def f"],
            ),
            (
                "function f() {}\nif (x) { module.exports = make(); }\nmodule.exports.f = f;",
                vec!["f=def f"],
            ),
            // A spread can have the name too, except before a sure property.
            (
                "exports.f = require('./a').f;\nif (x) { module.exports = { ...require('./b') }; }",
                vec!["*=./b", "f=from ./a f|from ./b f"],
            ),
            (
                "function f() {}\nmodule.exports = { f, ...require('./b') };",
                vec!["*=./b", "f=def f|from ./b f"],
            ),
            (
                "function f() {}\nmodule.exports = { ...require('./b'), f };",
                vec!["*=./b", "f=def f"],
            ),
            // A new function that uses the name is no longer the old one.
            (
                "let f = require('./a').f;\nf = function f() {};\nexports.f = f;",
                vec!["f=other"],
            ),
            (
                "let f = require('./a').f;\nf = () => f();\nexports.f = f;",
                vec!["f=other"],
            ),
            // An assignment that is only a part of its statement.
            (
                "module.exports = require('./a');\nx && (module.exports = require('./b'));",
                vec!["*=./a|./b"],
            ),
            (
                "exports.f = require('./a').f, exports.g = require('./b').g;",
                vec!["f=from ./a f", "g=from ./b g"],
            ),
            // The same object, perhaps with more.
            (
                "module.exports = require('./a');\nif (x) { module.exports = module.exports.default || module.exports; }",
                vec!["*=./a"],
            ),
            (
                "module.exports = require('./a');\nif (x) { module.exports = Object.assign(module.exports, more); }",
                vec!["*=./a"],
            ),
            // Only one of its values is the same object.
            (
                "module.exports = require('./a');\nif (x) { module.exports = y ? require('./b') : module.exports; }",
                vec!["*=./a|./b"],
            ),
            (
                "module.exports = require('./a');\nif (x) { module.exports = y ? make() : module.exports; }",
                vec![],
            ),
            (
                "module.exports = require('./a');\nif (x) { module.exports = custom || module.exports; }",
                vec![],
            ),
            (
                "module.exports = require('./a');\nif (x) { module.exports = y && module.exports; }",
                vec!["*=./a"],
            ),
            (
                "module.exports = require('./a');\nif (x) { module.exports = module.exports === null ? require('./b') : require('./c'); }",
                vec!["*=./a|./b|./c"],
            ),
            (
                "module.exports = require('./a');\nif (x) { module.exports = Object.assign(module.exports, require('./b')); }",
                vec!["*=./a|./b"],
            ),
            (
                "module.exports = { f: require('./a').f };\nif (x) { module.exports = Object.assign(module.exports, { f: other }); }",
                vec!["f=from ./a f|other"],
            ),
            // The later statement surely takes the name.
            (
                "function f() {}\nmodule.exports = require('./a');\nmodule.exports.f = f;",
                vec!["*=./a", "f=def f"],
            ),
            (
                "try { exports.f = require('./a').f; } finally { exports.f = require('./b').f; }",
                vec!["f=from ./b f"],
            ),
        ] {
            assert_eq!(given("a.js", content), expected, "{content}");
        }
    }

    /// The row that says which function the module is.
    fn itself(content: &str) -> Option<String> {
        let mut parser = Parser::new();
        let language = crate::index::languages::typescript::select_ts_language(None);
        parser.set_language(&language).unwrap();
        let tree = crate::index::syntax_tree::parse(&mut parser, content).unwrap();
        rows(false, tree.root_node(), content)
            .into_iter()
            .find(|row| row.bound_name == GIVEN_ITSELF)
            .map(|row| row.source_path.replace('\t', " "))
    }

    #[test]
    fn a_module_that_is_one_function_says_which() {
        for (content, expected) in [
            ("function load() {}\nmodule.exports = load;", "def load"),
            ("module.exports = load;\nfunction load() {}", "def load"),
            ("const load = () => {};\nmodule.exports = load;", "def load"),
            ("module.exports = function load() {};", "expr load "),
            ("module.exports = (a) => a;", "expr  "),
            ("exports = module.exports = function () {};", "expr  "),
            ("module.exports = exports.go = function () {};", "expr  go"),
            (
                "module.exports = function load() {};\n\
                 module.exports = Object.assign(module.exports, { a: 1 });",
                "expr load ",
            ),
            (
                "module.exports = function load() {};\nmodule.exports = module.exports || {};",
                "expr load ",
            ),
            (
                "exports = module.exports = function load() {};\nmodule.exports = exports;",
                "expr load ",
            ),
            (
                "const a = (module.exports = function load() {});",
                "expr load ",
            ),
            ("class Load {}\nmodule.exports = Load;", "class Load"),
            (
                "if (x) { module.exports = load; }\nfunction load() {}",
                "def load",
            ),
        ] {
            assert_eq!(itself(content).as_deref(), Some(expected), "{content}");
        }
        for content in [
            "module.exports = wrap(function () {});",
            "module.exports = load;",
            "const load = require('./load');\nmodule.exports = load;",
            "module.exports = class Load {};",
            "class Load {}\nfunction g() {}\nmodule.exports = Load;\nif (x) module.exports = g;",
            "module.exports = function () {};\nmodule.exports = { a };",
            "module.exports = function () {};\n(module.exports = { a }) && b;",
            "module.exports = function () {};\nconst b = (module.exports = { a });",
            "module.exports = function () {};\nmodule.exports = exports;",
            "module.exports = function () {};\nmodule.exports = { a: 'module.exports' };",
            "module.exports = function () {};\nmodule.exports = wrap(module.exports);",
            "module.exports = function () {};\nmodule.exports = { ...module.exports, a };",
            "module.exports = function () {};\nmodule.exports = Object.assign({}, module.exports);",
            "module.exports = function () {};\nmodule.exports = module.exports.default;",
            "function f() {}\nfunction g() {}\nmodule.exports = f;\nif (x) module.exports = g;",
            "if (x) module.exports = function () {};\nelse module.exports = function () {};",
            "function f() {}\nmodule.exports = f;\nif (x) module.exports = exports;",
            "exports.a = function () {};",
        ] {
            assert_eq!(itself(content), None, "{content}");
        }
    }
}
