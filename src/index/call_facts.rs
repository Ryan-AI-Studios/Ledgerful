//! What a Python or script file says about where its plain calls can lead
//! (0799), as rows of `file_bindings`.
//!
//! A name that a file takes from a module by an assignment, such as
//! `const { a } = require('./m')` or `f = m.f`, gets a row in the form of an
//! import, of the kind [`ASSIGNED`], so that the call is followed like one.
//! Any other assignment gives the file no name of another file.
//!
//! The other rows have a name that starts with `#`, which no call does, so
//! they never read as imports. Those of a Rust file say where its `use` and
//! its functions stand, see `languages::rust::use_places`.

use crate::index::bindings::{FileBinding, sort_bindings};
use crate::index::languages::typescript::{hosted_function, select_ts_language};
use crate::index::module_exports;
use miette::{IntoDiagnostic, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
/// Before a name that a script declares without a body, as `declare const a`:
/// another script gives it.
pub(crate) const BROUGHT_IN: &str = "#name:";
/// The kind of the rows of a Rust file, several lines to a name (0800).
pub(crate) const RUST_PLACE: &str = "rust_place";
/// The inline modules of a Rust file, `a::tests`.
pub(crate) const INLINE_MODULES: &str = "#mods";
/// Before the name of a function: the module, and the function around it.
pub(crate) const DECLARED_IN: &str = "#fn:";
/// Before the name a `use` binds, or `*`: the module, the function around it,
/// `pub` or nothing, and the path.
pub(crate) const USED_IN: &str = "#use:";
/// The row of the globs, `USED_IN` and `*`.
pub(crate) const GLOBS_IN: &str = "#use:*";
/// Before a Python name that the file takes from several places, as with
/// `try: from fast import f` and `except ImportError: from slow import f`. The
/// row holds all of them, one to a line.
pub(crate) const ALSO_FROM: &str = "#also:";
/// The row with the names of the methods that a script calls outside its named
/// functions, or a Python file outside any `def` (0909), one to a line: no edge
/// says so when such a call is not linked (0818).
pub(crate) const LOOSE_CALLS: &str = "#calls";
/// The kind of a row for a name that an assignment or a re-export takes from a
/// module. Unlike an import, it says nothing about `name.other()`.
pub(crate) const ASSIGNED: &str = "assigned";

/// Where an assigned name comes from.
#[derive(Clone, Copy)]
enum Origin<'c> {
    /// `require('./m')` and its like, with the path.
    Module(&'c str),
    /// A variable or an import that holds a module.
    Holder(&'c str),
}

/// `bound = origin` or `bound = origin.member`.
struct Take<'c> {
    bound: &'c str,
    origin: Origin<'c>,
    member: Option<&'c str>,
    /// Inside a Python function, where it names a local.
    local: bool,
}

#[derive(Default)]
struct Read<'c> {
    takes: Vec<Take<'c>>,
    declared: BTreeSet<&'c str>,
    /// The names of Python's `global` statements.
    globals: BTreeSet<&'c str>,
    /// See [`LOOSE_CALLS`].
    loose: BTreeSet<&'c str>,
    module: bool,
    open: bool,
}

/// Add the rows of `content` to `bindings`, which holds its imports. Rust,
/// Python and scripts get some.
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
        "rs" => return crate::index::languages::rust::use_places::add(content, bindings),
        _ => return Ok(()),
    };
    let mut parser = Parser::new();
    parser.set_language(&language).into_diagnostic()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let mut read = Read::default();
    let mut cursor = tree.walk();
    // Without recursion: a generated file can nest deeper than the stack. With
    // each node, whether it is inside a Python function or a `declare`, and
    // whether inside a script's function with a name.
    let mut nodes = vec![(tree.root_node(), false, false)];
    while let Some((node, inside, named)) = nodes.pop() {
        if python {
            read_python(node, inside, content, &mut read);
            if !named {
                read.loose.extend(python_called_method(node, content));
            }
        } else {
            read_script(node, inside, content, &mut read);
            if !named {
                read.loose.extend(called_method(node, content));
            }
        }
        // A Python lambda has no calls of its own in the index, so only a `def`
        // counts as named.
        let named = named
            || match python {
                true => node.kind() == "function_definition",
                false => is_named_function(node, content),
            };
        let inside = inside
            || matches!(
                node.kind(),
                "function_definition" | "lambda" | "ambient_declaration"
            );
        nodes.extend(
            node.children(&mut cursor)
                .map(|child| (child, inside, named)),
        );
    }

    let row = |bound_name: String| FileBinding {
        bound_name,
        source_path: String::new(),
        binding_kind: "call_fact".to_string(),
        is_enumerable: false,
        is_local: false,
    };
    let mut rows = assigned_rows(python, &read, bindings);
    rows.extend(module_exports::rows(python, tree.root_node(), content));
    rows.push(row(FILE_READ.to_string()));
    if read.module {
        rows.push(row(SCRIPT_MODULE.to_string()));
    }
    if read.open {
        rows.push(row(OPEN_NAMES.to_string()));
    }
    if !read.loose.is_empty() {
        rows.push(FileBinding {
            source_path: read.loose.iter().copied().collect::<Vec<_>>().join("\n"),
            ..row(LOOSE_CALLS.to_string())
        });
    }
    rows.extend(
        read.declared
            .iter()
            .map(|name| row(format!("{BROUGHT_IN}{name}"))),
    );
    bindings.append(&mut rows);
    if python {
        for (name, sources) in names_of_several_places(bindings) {
            bindings.push(FileBinding {
                source_path: sources.join("\n"),
                ..row(format!("{ALSO_FROM}{name}"))
            });
        }
    }
    // A file can `require` one module in many functions.
    sort_bindings(bindings);
    bindings.dedup_by(|a, b| {
        a.bound_name == b.bound_name
            && a.source_path == b.source_path
            && a.binding_kind == b.binding_kind
    });
    Ok(())
}

/// The names that several imports or assignments of a Python file give it, with
/// the places in the order of their names.
fn names_of_several_places(bindings: &[FileBinding]) -> Vec<(String, Vec<String>)> {
    let mut places: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for binding in bindings {
        if binding.binding_kind == "from_import" || binding.binding_kind == ASSIGNED {
            places
                .entry(binding.bound_name.as_str())
                .or_default()
                .insert(binding.source_path.as_str());
        }
    }
    places
        .into_iter()
        .filter(|(_, sources)| sources.len() > 1)
        .map(|(name, sources)| {
            let sources = sources.into_iter().map(str::to_string).collect();
            (name.to_string(), sources)
        })
        .collect()
}

/// The rows of the assigned names. Only here are the holders all known.
fn assigned_rows<'a>(
    python: bool,
    read: &Read<'a>,
    imports: &'a [FileBinding],
) -> Vec<FileBinding> {
    let mut holders: HashMap<&str, &str> = HashMap::new();
    for import in imports {
        let source = import.source_path.as_str();
        match import.binding_kind.as_str() {
            "import" if python => {
                holders.insert(&import.bound_name, source);
                // `import a.b` is also written `a.b.name`.
                holders.insert(source, source);
            }
            "from_import" if python => {
                holders.insert(&import.bound_name, source);
            }
            "import_namespace" => {
                holders.insert(&import.bound_name, source);
            }
            "import" if !source.contains('#') => {
                holders.insert(&import.bound_name, source);
            }
            _ => {}
        }
    }
    for take in &read.takes {
        if let (Origin::Module(module), None) = (take.origin, take.member) {
            holders.entry(take.bound).or_insert(module);
        }
    }

    read.takes
        .iter()
        .filter(|take| !take.local || read.globals.contains(take.bound))
        .filter_map(|take| {
            let module = match take.origin {
                Origin::Module(module) => module.to_string(),
                // `from . import a` is stored as `..a`, the module is `.a`.
                Origin::Holder(holder) if python => without_extra_dot(holders.get(holder)?),
                Origin::Holder(holder) => holders.get(holder)?.to_string(),
            };
            let source_path = match take.member {
                Some(member) if python => format!("{module}.{member}"),
                Some(member) if member != "default" => format!("{module}#{member}"),
                _ => module.clone(),
            };
            Some(FileBinding {
                bound_name: take.bound.to_string(),
                source_path,
                binding_kind: ASSIGNED.to_string(),
                is_enumerable: true,
                is_local: !python && module.starts_with('.'),
            })
        })
        .collect()
}

/// The module of an imported module as it is written: `.a` for `..a`, which
/// `from . import a` is stored as.
fn without_extra_dot(source: &str) -> String {
    match source.rsplit_once('.') {
        Some((dots, name)) if !dots.is_empty() && dots.chars().all(|c| c == '.') => {
            format!("{dots}{name}")
        }
        _ => source.to_string(),
    }
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

/// `inside` a function an assignment names a local, whose calls are never
/// linked and which no other function sees, unless it is `global`.
fn read_python<'c>(node: Node, inside: bool, content: &'c str, read: &mut Read<'c>) {
    match node.kind() {
        "assignment" => {
            let Some(left) = node.child_by_field_name("left") else {
                return;
            };
            // `globals()[name] = value`
            read.open |= left.kind() == "subscript"
                && left
                    .child_by_field_name("value")
                    .is_some_and(|value| is_globals(value, content));
            let Some(right) = node.child_by_field_name("right") else {
                return;
            };
            // `a, b = m.a, m.b`
            if matches!(left.kind(), "pattern_list" | "tuple_pattern")
                && matches!(right.kind(), "expression_list" | "tuple")
            {
                let (names, values) = (parts(left), parts(right));
                if names.len() == values.len() {
                    for (name, value) in names.into_iter().zip(values) {
                        taken_attribute(name, value, inside, content, read);
                    }
                }
            } else {
                taken_attribute(left, right, inside, content, read);
            }
        }
        // `globals().update(..)`
        "attribute" => {
            read.open |= node
                .child_by_field_name("object")
                .is_some_and(|object| is_globals(object, content))
                && node
                    .child_by_field_name("attribute")
                    .is_some_and(|name| text(name, content) == "update");
        }
        "global_statement" => {
            let mut cursor = node.walk();
            for name in node.named_children(&mut cursor) {
                read.globals.insert(text(name, content));
            }
        }
        _ => {}
    }
}

/// The named children without the comments between them.
fn parts(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|part| !part.is_extra())
        .collect()
}

/// `name = m.f`, also as `m.f if fast else None` and in parentheses.
fn taken_attribute<'c>(
    name: Node,
    mut value: Node,
    local: bool,
    content: &'c str,
    read: &mut Read<'c>,
) {
    while matches!(
        value.kind(),
        "parenthesized_expression" | "conditional_expression"
    ) {
        let Some(first) = parts(value).first().copied() else {
            return;
        };
        value = first;
    }
    if name.kind() == "identifier"
        && value.kind() == "attribute"
        && let Some(object) = value.child_by_field_name("object")
        && let Some(member) = value.child_by_field_name("attribute")
    {
        read.takes.push(Take {
            bound: text(name, content),
            origin: Origin::Holder(text(object, content)),
            member: Some(text(member, content)),
            local,
        });
    }
}

fn is_globals(node: Node, content: &str) -> bool {
    node.kind() == "call"
        && node
            .child_by_field_name("function")
            .is_some_and(|function| text(function, content) == "globals")
}

/// `name` of the call `x.name(..)`.
fn called_method<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    if node.kind() != "call_expression" {
        return None;
    }
    let callee = unwrapped(node.child_by_field_name("function")?);
    if callee.kind() != "member_expression" {
        return None;
    }
    let name = callee.child_by_field_name("property")?;
    Some(text(name, content))
}

/// The same for a Python `x.name()`.
fn python_called_method<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    if node.kind() != "call" {
        return None;
    }
    let callee = node.child_by_field_name("function")?;
    if callee.kind() != "attribute" {
        return None;
    }
    let name = callee.child_by_field_name("attribute")?;
    Some(text(name, content))
}

/// Whether the index has the function `node`, or the one that it holds, so that
/// the calls inside have a caller.
fn is_named_function(node: Node, content: &str) -> bool {
    match node.kind() {
        "function_declaration" | "generator_function_declaration" => true,
        // `[key]() {}` and `'a-b'() {}` have no name in the index. A method of an
        // object can have none: its calls are kept too.
        "method_definition" => {
            node.parent().is_some_and(|of| of.kind() == "class_body")
                && node
                    .child_by_field_name("name")
                    .is_some_and(|name| name.kind() == "property_identifier")
        }
        _ => hosted_function(node, content).is_some(),
    }
}

fn read_script<'c>(node: Node, ambient: bool, content: &'c str, read: &mut Read<'c>) {
    match node.kind() {
        "import_statement" => {
            read.module = true;
            // TypeScript's `import a = require('./a')` has no import clause.
            let mut cursor = node.walk();
            for clause in node.named_children(&mut cursor) {
                if clause.kind() == "import_require_clause"
                    && let Some(name) = clause.named_child(0)
                    && let Some(source) = clause.child_by_field_name("source")
                    && let Some(module) = string_of(source, content)
                {
                    read.takes.push(Take {
                        bound: text(name, content),
                        origin: Origin::Module(module),
                        member: None,
                        local: false,
                    });
                }
            }
        }
        "export_statement" => {
            read.module = true;
            if let Some(source) = node.child_by_field_name("source")
                && let Some(module) = string_of(source, content)
            {
                re_exported(node, module, content, read);
            }
        }
        "call_expression" => {
            read.module |= node
                .child_by_field_name("function")
                .is_some_and(|function| matches!(text(function, content), "require" | "import"));
        }
        "variable_declarator" => {
            let Some(name) = node.child_by_field_name("name") else {
                return;
            };
            match node.child_by_field_name("value") {
                Some(value) => assigned(name, value, content, read),
                None if ambient && name.kind() == "identifier" => {
                    read.declared.insert(text(name, content));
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
        "function_signature" if ambient => {
            if let Some(name) = node.child_by_field_name("name") {
                read.declared.insert(text(name, content));
            }
        }
        _ => {}
    }
}

/// `export { a, b as c } from '..'`
fn re_exported<'c>(node: Node, module: &'c str, content: &'c str, read: &mut Read<'c>) {
    let mut cursor = node.walk();
    for clause in node.named_children(&mut cursor) {
        if clause.kind() != "export_clause" {
            continue;
        }
        let mut cursor = clause.walk();
        for specifier in clause.named_children(&mut cursor) {
            let Some(name) = specifier.child_by_field_name("name") else {
                continue;
            };
            let alias = specifier.child_by_field_name("alias");
            read.takes.push(Take {
                bound: text(alias.unwrap_or(name), content),
                origin: Origin::Module(module),
                member: Some(text(name, content)),
                local: false,
            });
        }
    }
}

/// `target = value`, declared or not.
fn assigned<'c>(target: Node, value: Node, content: &'c str, read: &mut Read<'c>) {
    let value = unwrapped(value);
    let holder = || (value.kind() == "identifier").then(|| Origin::Holder(text(value, content)));
    match target.kind() {
        "identifier" => {
            let bound = text(target, content);
            let (origin, member) = if let Some(module) = loaded(value, content) {
                (Origin::Module(module), None)
            } else if value.kind() == "member_expression"
                && let Some(object) = value.child_by_field_name("object")
                && let Some(member) = value.child_by_field_name("property")
            {
                let object = unwrapped(object);
                let origin = match loaded(object, content) {
                    Some(module) => Origin::Module(module),
                    None if object.kind() == "identifier" => Origin::Holder(text(object, content)),
                    None => return,
                };
                (origin, Some(text(member, content)))
            } else {
                return;
            };
            read.takes.push(Take {
                bound,
                origin,
                member,
                local: false,
            });
        }
        "object_pattern" => {
            let module = loaded(value, content).or_else(|| loaded_by_path(value, content));
            let Some(origin) = module.map(Origin::Module).or_else(holder) else {
                return;
            };
            let mut cursor = target.walk();
            for property in target.named_children(&mut cursor) {
                if let Some((member, bound)) = taken_property(property, content) {
                    read.takes.push(Take {
                        bound,
                        origin,
                        member: Some(member),
                        local: false,
                    });
                }
            }
        }
        _ => {}
    }
}

/// The property and the name of one part of `{ a, b: c, d = 1 }`.
pub(crate) fn taken_property<'c>(node: Node, content: &'c str) -> Option<(&'c str, &'c str)> {
    match node.kind() {
        "shorthand_property_identifier_pattern" => Some((text(node, content), text(node, content))),
        "object_assignment_pattern" => taken_property(node.child_by_field_name("left")?, content),
        "pair_pattern" => {
            let key = text(node.child_by_field_name("key")?, content);
            let mut value = node.child_by_field_name("value")?;
            if value.kind() == "assignment_pattern" {
                value = value.child_by_field_name("left")?;
            }
            (value.kind() == "identifier").then(|| (key, text(value, content)))
        }
        _ => None,
    }
}

/// The names of a parameter or of the pattern of a declaration.
pub(crate) fn pattern_names<'c>(pattern: Node, content: &'c str) -> Vec<&'c str> {
    let mut names = Vec::new();
    let mut nodes = vec![pattern];
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                names.push(text(node, content));
            }
            "pair_pattern" => nodes.extend(node.child_by_field_name("value")),
            "assignment_pattern" | "object_assignment_pattern" => {
                nodes.extend(node.child_by_field_name("left"));
            }
            "required_parameter" | "optional_parameter" => nodes.extend(
                node.child_by_field_name("pattern")
                    .or_else(|| node.child_by_field_name("name")),
            ),
            "object_pattern" | "array_pattern" | "rest_pattern" | "formal_parameters" => {
                nodes.extend(parts(node));
            }
            _ => {}
        }
    }
    names
}

pub(crate) fn unwrapped(mut value: Node<'_>) -> Node<'_> {
    while matches!(
        value.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
            | "await_expression"
    ) {
        let Some(inner) = parts(value).first().copied() else {
            break;
        };
        value = inner;
    }
    value
}

pub(crate) fn string_of<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    (node.kind() == "string").then(|| text(node, content).trim_matches(|c| c == '"' || c == '\''))
}

/// The members that the statement or call `node` of a script gives an object, as
/// `(object, name)` (0911): `kit.go = ..`, `kit['go'] = ..`, also in a pattern,
/// and `Object.assign(kit, { go })` with what is like it. Without a name it can
/// be any member, as for `kit[key] = ..` and `Object.assign(kit, other)`.
pub(crate) fn written_members<'t, 'c>(
    node: Node<'t>,
    content: &'c str,
) -> Vec<(Node<'t>, Option<&'c str>)> {
    let target = match node.kind() {
        "assignment_expression" | "augmented_assignment_expression" => "left",
        "for_in_statement" if node.child_by_field_name("kind").is_none() => "left",
        "update_expression" => "argument",
        "call_expression" => return members_by_call(node, content),
        _ => return Vec::new(),
    };
    let mut found = Vec::new();
    let mut nodes: Vec<Node> = node.child_by_field_name(target).into_iter().collect();
    while let Some(node) = nodes.pop() {
        let node = unwrapped(node);
        let name = match node.kind() {
            "member_expression" => node
                .child_by_field_name("property")
                .map(|property| text(property, content)),
            "subscript_expression" => node
                .child_by_field_name("index")
                .and_then(|index| member_name(index, content)),
            "object_pattern" | "array_pattern" | "rest_pattern" => {
                nodes.extend(parts(node));
                continue;
            }
            "pair_pattern" => {
                nodes.extend(node.child_by_field_name("value"));
                continue;
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                nodes.extend(node.child_by_field_name("left"));
                continue;
            }
            _ => continue,
        };
        if let Some(object) = node.child_by_field_name("object") {
            found.push((unwrapped(object), name));
        }
    }
    found
}

/// The name that a key or an index says, `None` when it is computed.
fn member_name<'c>(key: Node, content: &'c str) -> Option<&'c str> {
    match key.kind() {
        "property_identifier" | "shorthand_property_identifier" | "number" => {
            Some(text(key, content))
        }
        _ => string_of(key, content),
    }
}

fn members_by_call<'t, 'c>(call: Node<'t>, content: &'c str) -> Vec<(Node<'t>, Option<&'c str>)> {
    let (Some(function), Some(arguments)) = (
        call.child_by_field_name("function"),
        call.child_by_field_name("arguments"),
    ) else {
        return Vec::new();
    };
    let function = text(function, content);
    if !function.starts_with("Object.") && !function.starts_with("Reflect.") {
        return Vec::new();
    }
    let arguments = parts(arguments);
    let Some((&object, rest)) = arguments.split_first() else {
        return Vec::new();
    };
    let object = unwrapped(object);
    match function {
        "Object.defineProperty" | "Reflect.defineProperty" | "Reflect.set" => {
            let name = rest.first().and_then(|name| member_name(*name, content));
            vec![(object, name)]
        }
        "Object.setPrototypeOf" | "Reflect.setPrototypeOf" => vec![(object, None)],
        "Object.assign" | "Object.defineProperties" => {
            let mut found = Vec::new();
            for source in rest {
                let source = unwrapped(*source);
                if source.kind() != "object" {
                    return vec![(object, None)];
                }
                for property in parts(source) {
                    let name = match property.kind() {
                        "pair" => property.child_by_field_name("key"),
                        "method_definition" => property.child_by_field_name("name"),
                        "comment" => continue,
                        _ => Some(property),
                    };
                    found.push((object, name.and_then(|name| member_name(name, content))));
                }
            }
            found
        }
        _ => Vec::new(),
    }
}

/// The path of `require('..')` and `import('..')`, also inside the helpers that
/// compilers put around them.
pub(crate) fn loaded<'c>(mut value: Node, content: &'c str) -> Option<&'c str> {
    loop {
        value = unwrapped(value);
        if value.kind() != "call_expression" {
            return None;
        }
        let function = text(value.child_by_field_name("function")?, content);
        // After a comment such as `/* webpackChunkName: "a" */`.
        let arguments = parts(value.child_by_field_name("arguments")?);
        let argument = *arguments.first()?;
        match function {
            "require" | "import" => return string_of(argument, content),
            "__importDefault" | "__importStar" | "__toESM" => value = argument,
            helper if helper.starts_with("_interopRequire") => value = argument,
            _ => return None,
        }
    }
}

/// The path of a loader of the project's own, as `load('src/lib/a.ts')`.
fn loaded_by_path<'c>(value: Node, content: &'c str) -> Option<&'c str> {
    if value.kind() != "call_expression" {
        return None;
    }
    let arguments = parts(value.child_by_field_name("arguments")?);
    let [argument] = arguments.as_slice() else {
        return None;
    };
    let path = string_of(*argument, content)?;
    [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]
        .iter()
        .any(|extension| path.ends_with(extension))
        .then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::references::extract_file_bindings;

    /// The rows that are added to the imports of `content`, as `name=source`.
    fn facts(file: &str, content: &str) -> Vec<String> {
        let path = Path::new(file);
        let mut rows = extract_file_bindings(path, content)
            .unwrap()
            .unwrap_or_default();
        add_call_facts(path, content, &mut rows).unwrap();
        rows.into_iter()
            .filter(|row| row.binding_kind == ASSIGNED || row.binding_kind == "call_fact")
            .map(|row| match row.source_path.is_empty() {
                true => row.bound_name,
                false => format!("{}={}", row.bound_name, row.source_path),
            })
            .collect()
    }

    #[test]
    fn the_names_that_are_taken_from_a_module_get_a_row() {
        assert_eq!(
            facts(
                "a.js",
                "const { a, b: c } = x;\nvar x = require('./x');\nconst d = require('./y').d;\n\
                 const e = x.other;\nconst f = window.f;\ng = make();\n\
                 function h() { const { a } = require('./x'); }\n"
            ),
            [
                "#module",
                "#read",
                "a=./x#a",
                "c=./x#b",
                "d=./y#d",
                "e=./x#other",
                "x=./x"
            ]
        );
        assert_eq!(
            facts(
                "a.js",
                "const { a } = await import(/* webpackChunkName: \"x\" */ './x');\n\
                 const b = (\n  // why\n  require(/* y */ './y').b\n);\n\
                 const { c } = load(/* z */ 'src/z.js');\n"
            ),
            ["#module", "#read", "a=./x#a", "b=./y#b", "c=src/z.js#c"]
        );
        assert_eq!(
            facts(
                "a.py",
                "import m\nf = m.f\ng = other.g\ndef run():\n    h = m.h\n    global i\n    \
                 i = m.i\nj = make()\n"
            ),
            ["#read", "f=m.f", "i=m.i"]
        );
        assert_eq!(
            facts(
                "a.py",
                "import m\na, b = m.a, m.b\n(c, d) = (m.c, other())\n\
                 e = m.e if m else None\nf, g = m.pair\n\
                 (  # first\n h, i) = (m.h, m.i  # last\n)\nj = (\n    m.j if m else None\n)\n"
            ),
            [
                "#read", "a=m.a", "b=m.b", "c=m.c", "e=m.e", "h=m.h", "i=m.i", "j=m.j"
            ]
        );
        assert_eq!(
            facts("a.py", "globals().update(x)\n"),
            ["#calls=update", "#open", "#read"]
        );
        assert_eq!(
            facts(
                "a.py",
                "try:\n    from fast import f, g\nexcept ImportError:\n    \
                 from slow import f\n    from fast import g\n"
            ),
            ["#also:f=fast.f\nslow.f", "#read"]
        );
        assert_eq!(facts("a.py", "globals()['a'] = 1\n"), ["#open", "#read"]);
        assert_eq!(
            facts(
                "a.ts",
                "declare const a: () => void;\ndeclare function b(): void;\n"
            ),
            ["#name:a", "#name:b", "#read"]
        );
        assert_eq!(facts("a.js", "function f() {}\n"), ["#read"]);
        // The calls of methods that have no function of the index around them.
        assert_eq!(
            facts(
                "a.js",
                "own.get(1).trim();\non(() => { own?.add(); });\nplain();\n\
                 function f() { own.inner(); }\nconst g = () => own.inner();\n\
                 class A { m() { own.inner(); } }\n"
            ),
            ["#calls=add\nget\ntrim", "#read"]
        );
        assert_eq!(
            facts(
                "a.py",
                "own.get(1).trim()\nrun(lambda: own.add())\nplain()\n\
                 def f():\n    own.inner()\n\
                 class A:\n    own.body()\n    def m(self):\n        own.inner()\n"
            ),
            ["#calls=add\nbody\nget\ntrim", "#read"]
        );
        assert!(facts("a.rs", "fn f() {}\n").is_empty());
    }
}
