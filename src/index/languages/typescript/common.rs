use crate::index::call_facts::{pattern_names, string_of, unwrapped};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::Node;

/// Whether a node of this kind is a function, with a body of its own.
pub(super) fn is_function(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
            | "arrow_function"
            | "method_definition"
    )
}

/// Whether a node only stands around an expression: `(f)`, `f as T`, `await f`.
pub(super) fn is_wrapper(kind: &str) -> bool {
    matches!(
        kind,
        "parenthesized_expression"
            | "as_expression"
            | "type_assertion"
            | "non_null_expression"
            | "satisfies_expression"
            | "await_expression"
            | "ts_non_null_expression"
    )
}

/// The arrow function, function expression or generator function expression
/// that `value` is, also inside wrappers.
pub(crate) fn function_value(mut value: Node<'_>) -> Option<Node<'_>> {
    loop {
        if matches!(
            value.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return Some(value);
        }
        if !is_wrapper(value.kind()) {
            return None;
        }
        let mut cursor = value.walk();
        let inner = value.named_children(&mut cursor).find(|child| {
            !child.is_extra() && !matches!(child.kind(), "type_annotation" | "type_arguments")
        });
        value = inner?;
    }
}

/// The name that `exports.name` or `module.exports.name` gives, as the target of
/// an assignment (0802).
pub(crate) fn exported_name<'c>(target: Node, content: &'c str) -> Option<&'c str> {
    if target.kind() != "member_expression" {
        return None;
    }
    let object = target.child_by_field_name("object")?;
    let object = object.utf8_text(content.as_bytes()).ok()?;
    let property = target.child_by_field_name("property")?;
    if !matches!(object, "exports" | "module.exports") || property.kind() != "property_identifier" {
        return None;
    }
    property.utf8_text(content.as_bytes()).ok()
}

/// The arrow function, function expression or generator function expression that
/// `host` gives a name, and that name (0802): a variable, a class field, `export
/// default` or `exports.name`.
pub(crate) fn hosted_function<'t, 'c>(
    host: Node<'t>,
    content: &'c str,
) -> Option<(Node<'t>, &'c str)> {
    let named = |kind: &str| -> Option<&'c str> {
        let name = host.child_by_field_name("name")?;
        let text = name.utf8_text(content.as_bytes()).ok();
        text.filter(|_| name.kind() == kind)
    };
    let (name, field) = match host.kind() {
        "variable_declarator" => (named("identifier")?, "value"),
        "public_field_definition" => (
            named("property_identifier").or_else(|| named("private_property_identifier"))?,
            "value",
        ),
        "export_statement" => ("default", "value"),
        "assignment_expression" => {
            let target = host.child_by_field_name("left")?;
            (exported_name(target, content)?, "right")
        }
        _ => return None,
    };
    function_value(host.child_by_field_name(field)?).map(|function| (function, name))
}

/// A function that a script writes as a method of one of its own names (0815).
pub(crate) struct Method<'c> {
    pub(crate) owner: &'c str,
    pub(crate) name: &'c str,
    /// The owner is declared with `export`, as for a class.
    pub(crate) public: bool,
    /// Written on the owner itself, not on its prototype (0816).
    pub(crate) is_static: bool,
}

/// What a script writes outside any function about its own names (0815).
#[derive(Default)]
pub(crate) struct ScriptMethods<'c> {
    /// The methods, by the id of the node of the function.
    pub(crate) methods: HashMap<usize, Method<'c>>,
    /// A function expression with a name of its own, by the id of its node: that
    /// name, which means it inside it, and the name of its row.
    pub(crate) own_names: HashMap<usize, (&'c str, String)>,
    /// The names in `own_names`.
    pub(crate) own: HashSet<&'c str>,
}

/// What a declaration outside any function gives its name.
enum Declared<'c> {
    /// A function, a class, or a variable whose value is one.
    Owner,
    /// `const p = X.prototype`, with `X`.
    Alias(&'c str),
    Other,
}

#[derive(Default)]
struct Declarations<'t, 'c> {
    declared: HashMap<&'c str, Vec<Declared<'c>>>,
    /// The names that an `export` declares.
    public: HashSet<&'c str>,
    /// The names that have a function as a symbol of their own.
    functions: HashSet<&'c str>,
    /// Names that are assigned anywhere, and outside any function.
    assigned: HashSet<&'c str>,
    assigned_outside: HashSet<&'c str>,
    /// The methods of classes and interfaces, which keep their rows.
    taken: HashSet<(&'c str, &'c str)>,
    /// `target = value` outside any function.
    assignments: Vec<(Node<'t>, Node<'t>)>,
    /// How often `X.name` is assigned, anywhere in the file (0846).
    written: HashMap<(&'c str, &'c str), usize>,
    /// The static members of classes, also those that are no function (0846).
    statics: HashSet<(&'c str, &'c str)>,
    /// The functions that are the value of a variable, with its name.
    variables: Vec<(Node<'t>, &'c str)>,
}

fn text_of<'c>(node: Node, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

fn field_text<'c>(node: Node, field: &str, content: &'c str) -> Option<&'c str> {
    node.child_by_field_name(field)
        .map(|part| text_of(part, content))
}

fn named_parts(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|part| !part.is_extra())
        .collect()
}

/// The `X` and `name` of `X.name` or `X['name']`.
fn member_of<'c>(target: Node, content: &'c str) -> Option<(&'c str, &'c str)> {
    let object = unwrapped(target.child_by_field_name("object")?);
    if object.kind() != "identifier" {
        return None;
    }
    let name = match target.kind() {
        "member_expression" => field_text(target, "property", content)?,
        "subscript_expression" => string_of(target.child_by_field_name("index")?, content)?,
        _ => return None,
    };
    Some((text_of(object, content), name))
}

/// The `X` of `X.prototype`.
fn prototype_of<'c>(value: Node, content: &'c str) -> Option<&'c str> {
    let value = unwrapped(value);
    if value.kind() != "member_expression"
        || field_text(value, "property", content) != Some("prototype")
    {
        return None;
    }
    let object = unwrapped(value.child_by_field_name("object")?);
    (object.kind() == "identifier").then(|| text_of(object, content))
}

impl<'t, 'c> Declarations<'t, 'c> {
    fn declare(&mut self, name: &'c str, what: Declared<'c>, export: bool) {
        if export {
            self.public.insert(name);
        }
        self.declared.entry(name).or_default().push(what);
    }

    fn assign(&mut self, target: Node, inside: bool, content: &'c str) {
        if let Some(member) = member_of(target, content) {
            *self.written.entry(member).or_default() += 1;
        }
        for name in pattern_names(target, content) {
            self.assigned.insert(name);
            if !inside {
                self.assigned_outside.insert(name);
            }
        }
    }

    /// `name = value` of a declaration outside any function.
    fn variable(&mut self, node: Node<'t>, export: bool, content: &'c str) {
        let Some(name) = node.child_by_field_name("name") else {
            return;
        };
        if name.kind() != "identifier" {
            for name in pattern_names(name, content) {
                self.declare(name, Declared::Other, export);
            }
            return;
        }
        let name = text_of(name, content);
        let Some(value) = node.child_by_field_name("value") else {
            self.declare(name, Declared::Other, export);
            return;
        };
        if unwrapped(value).kind() == "class"
            && let Some(body) = unwrapped(value).child_by_field_name("body")
        {
            self.statics(name, body, content);
        }
        if let Some(function) = function_value(value) {
            self.functions.insert(name);
            self.variables.push((function, name));
        }
        // `var X = module.exports = function ..`
        let mut last = unwrapped(value);
        while last.kind() == "assignment_expression"
            && let Some(right) = last.child_by_field_name("right")
        {
            last = unwrapped(right);
        }
        let what = if function_value(last).is_some() || last.kind() == "class" {
            Declared::Owner
        } else if let Some(owner) = prototype_of(value, content) {
            Declared::Alias(owner)
        } else {
            Declared::Other
        };
        self.declare(name, what, export);
    }

    fn statics(&mut self, owner: &'c str, body: Node, content: &'c str) {
        for member in named_parts(body) {
            let mut cursor = member.walk();
            if member
                .children(&mut cursor)
                .any(|child| child.kind() == "static")
                && let Some(name) = field_text(member, "name", content)
            {
                self.statics.insert((owner, name));
            }
        }
    }

    /// The file, without recursion: a generated one can nest deeper than the
    /// stack.
    fn read(root: Node<'t>, content: &'c str) -> Self {
        let mut read = Self::default();
        // With each node, whether it is inside a function or what has names of
        // its own, and whether `export` stands right before it.
        let mut nodes = vec![(root, false, false)];
        while let Some((node, inside, export)) = nodes.pop() {
            let kind = node.kind();
            match kind {
                "ambient_declaration" => continue,
                "function_declaration" | "generator_function_declaration" if !inside => {
                    if let Some(name) = field_text(node, "name", content) {
                        read.functions.insert(name);
                        read.declare(name, Declared::Owner, export);
                    }
                }
                "class_declaration" | "abstract_class_declaration" | "interface_declaration" => {
                    let owner = field_text(node, "name", content);
                    if let Some(owner) = owner
                        && !inside
                        && kind != "interface_declaration"
                    {
                        read.declare(owner, Declared::Owner, export);
                    }
                    if let Some(owner) = owner
                        && let Some(body) = node.child_by_field_name("body")
                    {
                        read.statics(owner, body, content);
                        for member in named_parts(body) {
                            let is_field = member.kind() == "public_field_definition";
                            let has_function = member
                                .child_by_field_name("value")
                                .and_then(function_value)
                                .is_some();
                            if let Some(name) = field_text(member, "name", content)
                                && (!is_field || has_function)
                            {
                                read.taken.insert((owner, name));
                            }
                        }
                    }
                }
                "enum_declaration" if !inside => {
                    if let Some(name) = field_text(node, "name", content) {
                        read.declare(name, Declared::Other, export);
                    }
                }
                "variable_declarator" if !inside => {
                    // The `export` stands before the whole statement.
                    read.variable(node, export, content);
                }
                "catch_clause" if !inside => {
                    if let Some(parameter) = node.child_by_field_name("parameter") {
                        for name in pattern_names(parameter, content) {
                            read.declare(name, Declared::Other, false);
                        }
                    }
                }
                "for_in_statement" => {
                    if let Some(left) = node.child_by_field_name("left") {
                        if node.child_by_field_name("kind").is_none() {
                            read.assign(left, inside, content);
                        } else if !inside {
                            for name in pattern_names(left, content) {
                                read.declare(name, Declared::Other, false);
                            }
                        }
                    }
                }
                "assignment_expression" | "augmented_assignment_expression" => {
                    if let Some(left) = node.child_by_field_name("left") {
                        read.assign(left, inside, content);
                        if !inside
                            && kind == "assignment_expression"
                            && let Some(right) = node.child_by_field_name("right")
                        {
                            read.assignments.push((left, right));
                        }
                    }
                }
                "update_expression" => {
                    if let Some(argument) = node.child_by_field_name("argument") {
                        read.assign(argument, inside, content);
                    }
                }
                _ => {}
            }
            let inside = inside
                || is_function(kind)
                || matches!(kind, "class_body" | "internal_module" | "module");
            let export = kind == "export_statement"
                || (export && matches!(kind, "lexical_declaration" | "variable_declaration"));
            let mut cursor = node.walk();
            nodes.extend(
                node.named_children(&mut cursor)
                    .map(|child| (child, inside, export)),
            );
        }
        read
    }

    /// Whether `name` is a function or a class of the file that can have methods.
    fn is_owner(&self, name: &str) -> bool {
        !matches!(name, "module" | "exports" | "window")
            && !self.assigned_outside.contains(name)
            && self
                .declared
                .get(name)
                .is_some_and(|all| all.iter().all(|what| matches!(what, Declared::Owner)))
    }

    /// The `X` that `name` stands for, as `const name = X.prototype` that is
    /// declared once and never assigned again.
    fn alias(&self, name: &str) -> Option<&'c str> {
        match self.declared.get(name)?.as_slice() {
            [Declared::Alias(owner)] if !self.assigned.contains(name) => Some(*owner),
            _ => None,
        }
    }

    fn add(
        &self,
        found: &mut ScriptMethods<'c>,
        function: Node,
        (owner, name, is_static): (&'c str, &'c str, bool),
        content: &'c str,
    ) {
        if self.taken.contains(&(owner, name)) {
            return;
        }
        let public = self.public.contains(owner);
        if let Some(own) = own_name(function, content) {
            let row = format!("{owner}.{name}");
            found.own_names.insert(function.id(), (own, row));
        }
        found.methods.insert(
            function.id(),
            Method {
                owner,
                name,
                public,
                is_static,
            },
        );
    }

    /// `X.prototype = { .. }`
    fn object(
        &self,
        found: &mut ScriptMethods<'c>,
        object: Node,
        owner: &'c str,
        content: &'c str,
    ) {
        for part in named_parts(object) {
            let (key, function) = match part.kind() {
                "method_definition" => (part.child_by_field_name("name"), Some(part)),
                "pair" => (
                    part.child_by_field_name("key"),
                    part.child_by_field_name("value").and_then(function_value),
                ),
                _ => continue,
            };
            if let (Some(key), Some(function)) = (key, function)
                && key.kind() == "property_identifier"
            {
                let method = (owner, text_of(key, content), false);
                self.add(found, function, method, content);
            }
        }
    }

    /// `X.prototype.name = f`, `p.name = f`, `X.name = f` and
    /// `X.prototype = { .. }`.
    fn assignment(
        &self,
        found: &mut ScriptMethods<'c>,
        target: Node,
        value: Node,
        content: &'c str,
    ) {
        if target.kind() != "member_expression" {
            return;
        }
        let (Some(object), Some(property)) = (
            target.child_by_field_name("object"),
            target.child_by_field_name("property"),
        ) else {
            return;
        };
        if property.kind() != "property_identifier" {
            return;
        }
        let object = unwrapped(object);
        let name = text_of(property, content);
        if name == "prototype" {
            let value = unwrapped(value);
            let owner = text_of(object, content);
            if object.kind() == "identifier" && value.kind() == "object" && self.is_owner(owner) {
                self.object(found, value, owner, content);
            }
            return;
        }
        let Some(function) = function_value(value) else {
            return;
        };
        let (owner, is_static) = if object.kind() == "identifier" {
            let written = text_of(object, content);
            match self.alias(written) {
                Some(owner) => (Some(owner), false),
                None => (Some(written), true),
            }
        } else {
            (prototype_of(object, content), false)
        };
        if let Some(owner) = owner
            && self.is_owner(owner)
        {
            self.add(found, function, (owner, name, is_static), content);
        }
    }
}

/// The own name of a function expression.
fn own_name<'c>(function: Node, content: &'c str) -> Option<&'c str> {
    if !matches!(
        function.kind(),
        "function_expression" | "generator_function"
    ) {
        return None;
    }
    field_text(function, "name", content)
}

/// Which functions of a script are methods of its own names, and which have a
/// name of their own that leads to a row. The symbols, the calls and the facts
/// of a file all ask this.
pub(crate) fn script_methods<'c>(root: Node, content: &'c str) -> ScriptMethods<'c> {
    let read = Declarations::read(root, content);
    let mut found = ScriptMethods::default();
    for &(target, value) in &read.assignments {
        read.assignment(&mut found, target, value, content);
        if let Some(name) = exported_name(target, content)
            && !read.functions.contains(name)
            && let Some(function) = function_value(value)
            && let Some(own) = own_name(function, content)
        {
            found
                .own_names
                .insert(function.id(), (own, name.to_string()));
        }
    }
    for &(function, name) in &read.variables {
        if let Some(own) = own_name(function, content) {
            found
                .own_names
                .insert(function.id(), (own, name.to_string()));
        }
    }
    found.own = found.own_names.values().map(|(own, _)| *own).collect();
    found
}

/// What a script writes to `X.prototype` outside functions, classes and
/// namespaces, by `X`: the names (0900). `None` when any name can be among
/// them, as after `X.prototype = ..` or `Object.assign(X.prototype, ..)`.
pub(crate) type PrototypeWrites<'c> = BTreeMap<&'c str, Option<BTreeSet<&'c str>>>;

pub(crate) fn prototype_writes<'c>(root: Node, content: &'c str) -> PrototypeWrites<'c> {
    let mut found = PrototypeWrites::new();
    if !content.contains("prototype") {
        return found;
    }
    // `const p = X.prototype`, and the writes to a plain name, which can be one.
    let mut aliases: HashMap<&'c str, &'c str> = HashMap::new();
    let mut by_name: Vec<(&'c str, Option<&'c str>)> = Vec::new();
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        let kind = node.kind();
        if is_function(kind) || matches!(kind, "class_body" | "internal_module" | "module") {
            continue;
        }
        match kind {
            "variable_declarator" => {
                if let Some(name) = node.child_by_field_name("name")
                    && let Some(value) = node.child_by_field_name("value")
                    && let Some(owner) = prototype_of(value, content)
                {
                    aliases.insert(text_of(name, content), owner);
                }
            }
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left") {
                    let left = unwrapped(left);
                    let name = match left.kind() {
                        "member_expression" => field_text(left, "property", content),
                        "subscript_expression" => left
                            .child_by_field_name("index")
                            .and_then(|index| string_of(index, content)),
                        _ => None,
                    };
                    let object = left
                        .child_by_field_name("object")
                        .filter(|_| {
                            matches!(left.kind(), "member_expression" | "subscript_expression")
                        })
                        .map(unwrapped);
                    if let Some(object) = object {
                        if let Some(owner) = prototype_of(object, content) {
                            prototype_write(&mut found, owner, name);
                        } else if object.kind() == "identifier" {
                            let object = text_of(object, content);
                            if name == Some("prototype") {
                                prototype_write(&mut found, object, None);
                            } else {
                                by_name.push((object, name));
                            }
                        }
                    }
                }
            }
            "call_expression" => {
                let called = field_text(node, "function", content).unwrap_or_default();
                let arguments = node
                    .child_by_field_name("arguments")
                    .filter(|_| {
                        matches!(
                            called,
                            "Object.assign" | "Object.defineProperty" | "Object.defineProperties"
                        )
                    })
                    .map(named_parts)
                    .unwrap_or_default();
                if let Some(&first) = arguments.first() {
                    let name = arguments
                        .get(1)
                        .filter(|_| called == "Object.defineProperty")
                        .and_then(|&name| string_of(name, content));
                    let first = unwrapped(first);
                    if let Some(owner) = prototype_of(first, content) {
                        prototype_write(&mut found, owner, name);
                    } else if first.kind() == "identifier" {
                        by_name.push((text_of(first, content), name));
                    }
                }
            }
            _ => {}
        }
        nodes.extend(named_parts(node));
    }
    for (object, name) in by_name {
        if let Some(&owner) = aliases.get(object) {
            prototype_write(&mut found, owner, name);
        }
    }
    found
}

fn prototype_write<'c>(found: &mut PrototypeWrites<'c>, owner: &'c str, name: Option<&'c str>) {
    let names = found.entry(owner).or_insert_with(|| Some(BTreeSet::new()));
    match (name, names) {
        (Some(name), Some(names)) => {
            names.insert(name);
        }
        (None, names) => *names = None,
        (Some(_), None) => {}
    }
}

/// `X.name = Y` of a script (0846): `X` a function or a class of the file, and
/// `Y` a plain name.
pub(crate) struct MemberValue<'c> {
    pub(crate) owner: &'c str,
    pub(crate) name: &'c str,
    pub(crate) value: &'c str,
}

/// The assignments `X.name = Y` that stand by themselves outside any function
/// and block, where `X.name` is assigned once, `X` has no method or static field
/// `name` of its own, and `Y` is assigned nowhere and declared at most once
/// outside any function. What `Y` is, the reader of the file's imports says.
pub(crate) fn member_values<'c>(root: Node, content: &'c str) -> Vec<MemberValue<'c>> {
    let read = Declarations::read(root, content);
    let mut methods = ScriptMethods::default();
    for &(target, value) in &read.assignments {
        read.assignment(&mut methods, target, value, content);
    }
    let methods: HashSet<(&str, &str)> = methods
        .methods
        .values()
        .map(|method| (method.owner, method.name))
        .collect();
    let mut found = Vec::new();
    for &(target, value) in &read.assignments {
        let value = unwrapped(value);
        if target.kind() != "member_expression" || value.kind() != "identifier" {
            continue;
        }
        let Some((owner, name)) = member_of(target, content) else {
            continue;
        };
        // Its own statement of the file: not in a block, a condition or a chain.
        let alone = target
            .parent()
            .and_then(|assignment| assignment.parent())
            .filter(|statement| statement.kind() == "expression_statement")
            .and_then(|statement| statement.parent())
            .is_some_and(|around| around.kind() == "program");
        let value = text_of(value, content);
        let member = (owner, name);
        if alone
            && name != "prototype"
            && read.written.get(&member) == Some(&1)
            && read.is_owner(owner)
            && !read.taken.contains(&member)
            && !read.statics.contains(&member)
            && !methods.contains(&member)
            && !read.assigned.contains(value)
            && read.declared.get(value).is_none_or(|all| all.len() == 1)
        {
            found.push(MemberValue { owner, name, value });
        }
    }
    found
}

/// Extract the method name from a member_expression (e.g. obj.method -> "method").
/// Used by routes/observability which need the bare method name.
pub fn extract_ts_member_name(node: Node, content: &str) -> String {
    let mut cursor = node.walk();
    let mut last_ident = String::new();
    for child in node.children(&mut cursor) {
        if child.kind() == "property_identifier" || child.kind() == "identifier" {
            last_ident = child
                .utf8_text(content.as_bytes())
                .unwrap_or("")
                .to_string();
        }
    }
    last_ident
}

/// Extract a dotted `receiver.field` form from a TS member_expression.
///
/// Mirrors Go's cross-package callee shape so external members like
/// `axios.get` are not collapsed to bare `get` (0089 Part B / DoD-9).
pub fn extract_ts_member_qualified(node: Node, content: &str) -> String {
    let text = node.utf8_text(content.as_bytes()).unwrap_or("").trim();
    if text.is_empty() {
        return String::new();
    }
    // Simple identifier paths (no optional chaining / computed members).
    if text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$')
    {
        return text.to_string();
    }
    let obj = extract_ts_object_name(node, content);
    let field = extract_ts_member_name(node, content);
    if obj.is_empty() {
        field
    } else if field.is_empty() {
        obj
    } else {
        format!("{obj}.{field}")
    }
}

/// Extract the object name from a member_expression (e.g. app.get -> "app").
pub fn extract_ts_object_name(node: Node, content: &str) -> String {
    let mut cursor = node.walk();
    // The first child is typically the object
    for child in node.children(&mut cursor) {
        if child.kind() == "identifier" || child.kind() == "member_expression" {
            // For simple identifiers, return the name.
            // For nested member expressions (e.g. this.app), take the last identifier.
            if child.kind() == "identifier" {
                return child
                    .utf8_text(content.as_bytes())
                    .unwrap_or("")
                    .to_string();
            }
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::member_values;
    use crate::index::languages::parse_symbols;
    use crate::index::symbols::SymbolKind;
    use std::path::Path;

    /// `qualified name@line` of the functions and methods, `m` before a method
    /// and `pub` after a public one, in the order of the lines.
    fn rows(file: &str, content: &str) -> Vec<String> {
        let symbols = parse_symbols(Path::new(file), content).unwrap().unwrap();
        let mut rows: Vec<(i32, String)> = symbols
            .into_iter()
            .filter(|s| matches!(s.kind, SymbolKind::Function | SymbolKind::Method))
            .map(|s| {
                let method = if s.kind == SymbolKind::Method {
                    "m "
                } else {
                    ""
                };
                let public = if s.is_public { " pub" } else { "" };
                let line = s.line_start.unwrap();
                let name = s.qualified_name.unwrap_or(s.name);
                (line, format!("{method}{name}@{line}{public}"))
            })
            .collect();
        rows.sort();
        rows.into_iter().map(|(_, row)| row).collect()
    }

    const CASES: &[(&str, &[&str])] = &[
        // Each form of a function value, on the prototype and on the owner.
        (
            "function List() {}\n\
             List.prototype.push = function (x) {};\n\
             List.prototype.map = (f) => 1;\n\
             List.prototype.walk = function* () {};\n\
             List.of = function of() {};\n",
            &[
                "List@1",
                "m List.push@2",
                "m List.map@3",
                "m List.walk@4",
                "m List.of@5",
            ],
        ),
        // A class, and variables whose value is a function or a class.
        (
            "class A {}\n\
             var B = function () {};\n\
             const C = class {};\n\
             let D = (() => 1);\n\
             A.prototype.a = function () {};\n\
             B.prototype.b = function () {};\n\
             C.c = function () {};\n\
             D.d = async () => 1;\n",
            &["B@2", "D@4", "m A.a@5", "m B.b@6", "m C.c@7", "m D.d@8"],
        ),
        // An alias of the prototype.
        (
            "function L() {}\n\
             const p = L.prototype;\n\
             var q = L.prototype;\n\
             p.a = function () {};\n\
             q.b = () => 1;\n\
             if (x) { p.c = function () {}; }\n",
            &["L@1", "m L.a@4", "m L.b@5", "m L.c@6"],
        ),
        // An object as the prototype, with comments.
        (
            "function L() {}\n\
             L.prototype = {\n\
             // a comment\n\
             constructor: L,\n\
             a: /* one */ function () {},\n\
             /* another */ b() {},\n\
             c: () => 1,\n\
             'd': function () {},\n\
             e: L.prototype.a,\n\
             f: 1,\n\
             };\n",
            &["L@1", "m L.a@5", "m L.b@6", "m L.c@7"],
        ),
        // Public as for a class.
        (
            "export function L() {}\n\
             L.prototype.a = function () {};\n\
             export const M = function () {};\n\
             M.b = function () {};\n\
             function N() {}\n\
             N.c = function () {};\n\
             module.exports = N;\n",
            &[
                "L@1 pub",
                "m L.a@2 pub",
                "M@3 pub",
                "m M.b@4 pub",
                "N@5",
                "m N.c@6",
            ],
        ),
        // A variable that the module is too.
        (
            "var L = module.exports = function () {};\n\
             L.a = function () {};\n",
            &["src.lib.default@1 pub", "m L.a@2"],
        ),
        // No owner that the file declares, and forms that are not read.
        (
            "const o = {};\n\
             o.a = function () {};\n\
             o.prototype.b = function () {};\n\
             X.prototype.c = function () {};\n\
             module.d = function () {};\n\
             window.e = function () {};\n\
             function F() { this.f = function () {}; F.prototype.g = function () {}; }\n\
             Object.assign(F.prototype, { h: function () {} });\n\
             F.prototype.i = F.prototype.g;\n\
             Object.defineProperty(F.prototype, 'j', { value: function () {} });\n\
             F.prototype['k'] = function () {};\n\
             F['l'] = function () {};\n\
             F.prototype.m.n = function () {};\n\
             F.prototype = function () {};\n",
            &["F@7"],
        ),
        (
            "function window() {}\n\
             window.a = function () {};\n",
            &["window@1"],
        ),
        // A name that is, or becomes, something else.
        (
            "var A = function () {};\n\
             A = wrap(A);\n\
             A.x = function () {};\n\
             function B() {}\n\
             var B;\n\
             B.y = function () {};\n\
             let C;\n\
             C.z = function () {};\n\
             function f(D) { D.prototype.w = function () {}; }\n\
             E.v = function () {};\n",
            &["A@1", "B@4", "f@9"],
        ),
        // An alias that gets a second value.
        (
            "function L() {}\n\
             var p = L.prototype;\n\
             p = other;\n\
             p.a = function () {};\n\
             var q = L.prototype;\n\
             function re() { q = 1; }\n\
             q.b = function () {};\n\
             var r = L.prototype;\n\
             var r = L.prototype;\n\
             r.c = function () {};\n",
            &["L@1", "re@6"],
        ),
        // A method of the class keeps its row.
        (
            "class C {\n\
             push() {}\n\
             static of() {}\n\
             pop = () => 1;\n\
             }\n\
             C.prototype.push = function () {};\n\
             C.of = function () {};\n\
             C.prototype.pop = function () {};\n\
             C.prototype.add = function () {};\n",
            &["m C.push@2", "m C.of@3", "m C.pop@4", "m C.add@9"],
        ),
        // Twins share a name; a function inside one with a namesake gets its own.
        (
            "function L() {}\n\
             L.prototype.a = function () {\n\
             function help() {}\n\
             };\n\
             L.prototype.a = function () {};\n\
             function help() {}\n",
            &["L@1", "m L.a@2", "L::a::help@3", "m L.a@5", "help@6"],
        ),
    ];

    #[test]
    fn a_function_written_on_a_name_of_the_file_is_its_method() {
        for &(content, expected) in CASES {
            for file in ["src/lib.js", "src/lib.ts"] {
                assert_eq!(rows(file, content), expected, "{file}: {content}");
            }
        }
    }

    #[test]
    fn a_typed_prototype_and_an_interface_that_has_the_method() {
        let content = "function L() {}\n\
                       (L.prototype as any).a = function (x: number): void {};\n\
                       interface I { m(): void }\n\
                       const I = function () {};\n\
                       I.m = function () {};\n\
                       declare const Z: any;\n\
                       Z.prototype.q = function () {};\n";
        assert_eq!(
            rows("src/lib.ts", content),
            ["L@1", "m L.a@2", "m I.m@3", "I@4"]
        );
    }

    /// `X.name=Y` of each assignment that is taken (0846).
    fn taken(content: &str) -> Vec<String> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TSX.into())
            .unwrap();
        let tree = parser.parse(content, None).unwrap();
        member_values(tree.root_node(), content)
            .into_iter()
            .map(|found| format!("{}.{}={}", found.owner, found.name, found.value))
            .collect()
    }

    #[test]
    fn a_name_written_on_a_function_or_class_of_the_file_is_taken() {
        for before in [
            "function X() {}",
            "class X {}",
            "const X = () => null;",
            "export default function X() {}",
            "class X { name = 1; }",
            "class X { static other() {} }",
        ] {
            assert_eq!(
                taken(&format!("{before}\nX.name = Y;")),
                ["X.name=Y"],
                "{before}"
            );
        }
    }

    #[test]
    fn a_name_that_is_not_sure_is_not_taken() {
        for content in [
            // No function or class of the file.
            "X.name = Y;",
            "import X from './x';\nX.name = Y;",
            "const X = {};\nX.name = Y;",
            "const X = memo(f);\nX.name = Y;",
            "function X() {}\nX = other;\nX.name = Y;",
            // An alias or the prototype.
            "function X() {}\nconst p = X.prototype;\np.name = Y;",
            "function X() {}\nX.prototype.name = Y;",
            "function X() {}\nX.prototype = Y;",
            // Not by itself at the top of the file.
            "function X() {}\nfunction f() { X.name = Y; }",
            "function X() {}\nif (a) { X.name = Y; }",
            "function X() {}\n{ X.name = Y; }",
            "function X() {}\na && (X.name = Y);",
            "function X() {}\nX.other = X.name = Y;",
            "function X() {}\nX.name = Y, a();",
            // Assigned more than once, also inside a function.
            "function X() {}\nX.name = Y;\nX.name = Z;",
            "function X() {}\nX.name = Y;\nfunction f() { X.name = Z; }",
            "function X() {}\nX.name = Y;\nX['name'] = Z;",
            "function X() {}\nX.name = Y;\nX.name ||= Z;",
            // A method or static field of its own.
            "class X { name() {} }\nX.name = Y;",
            "class X { static name = Y; }\nX.name = Y;",
            "const X = class { static name = 1; };\nX.name = Y;",
            "function X() {}\nX.prototype.name = function () {};\nX.name = Y;",
            // No plain name that keeps its value.
            "function X() {}\nX.name = Y.z;",
            "function X() {}\nX['name'] = Y;",
            "function X() {}\nlet Y = a;\nY = b;\nX.name = Y;",
            "function X() {}\nvar Y = a;\nvar Y = b;\nX.name = Y;",
            "function X() {}\nObject.assign(X, { Y });",
        ] {
            assert_eq!(taken(content), Vec::<String>::new(), "{content}");
        }
    }
}
